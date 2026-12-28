//! Manual resource search (`FR-07`): an administrator asks every search plugin about one
//! title at once and takes one release. A magnet goes to the downloader, like a subscription
//! download; a 115 share goes back to the browser, which receives or direct-ingests it.

use std::collections::HashSet;

use futures_util::future::join_all;
use meridian_db::{AcquisitionRepo, NewAcquisitionParams, PluginInstanceRecord, RequestRepo};
use meridian_media::{ChosenWork, parse_media_filename, release_names_title};
use meridian_plugin_host::{ResourceCandidate, ResourceQuery};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::acquisition::{
    Downloader, RAPID_DOWNLOADER, is_season_token, magnet_hash, pending_target, pick_downloader,
    pick_offline115, served_by, submit, workspace_account,
};
use crate::rapid_ingest::{enqueue_rapid_transfer, parse_rapid_plan};
use crate::requests;
use crate::routes::shares::work_folder;
use crate::state::AppState;
use crate::unlock::{
    Channel, Channels, Purchase, ResolveError, book, resolve_link, unlock_cost, work_key,
};

/// The title being searched.
#[derive(Debug, Deserialize)]
pub struct MediaQuery {
    /// `movie`, `tv` or `anime`.
    pub kind: String,
    pub tmdb_id: Option<i64>,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<u16>,
    pub season: Option<u32>,
}

/// A release, and whether its name names the searched title.
#[derive(Debug, Serialize)]
pub struct FoundRelease {
    #[serde(flatten)]
    pub candidate: ResourceCandidate,
    pub matched: bool,
}

/// What one search plugin found.
#[derive(Debug, Serialize)]
pub struct SourceResults {
    pub instance_id: Uuid,
    pub name: String,
    /// What the site calls its points.
    pub unit: String,
    pub releases: Vec<FoundRelease>,
    pub error: Option<String>,
}

/// Body of `POST /api/v1/discover/resources/take` and `/rapid-preview`.
#[derive(Debug, Deserialize)]
pub struct TakeRequest {
    pub instance_id: Uuid,
    pub candidate: ResourceCandidate,
    pub season: Option<i32>,
    /// The title it was searched for, to credit the download to its subscription.
    #[serde(default)]
    pub media: Option<MediaRef>,
    /// Optional subset of SHA-1 hashes to rapid-upload from a multi-file release.
    #[serde(default)]
    pub selected_files: Vec<String>,
}

/// Redacted file entry returned by `POST /api/v1/discover/resources/rapid-preview` (never exposes `token`).
#[derive(Debug, Clone, Serialize)]
pub struct RapidPreviewFile {
    pub file_name: String,
    pub sha1: String,
    pub size_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode_number: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub points: Option<u32>,
}

/// Preview outcome returned before committing a multi-file rapid upload.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RapidPreviewResponse {
    Rapid {
        #[serde(skip_serializing_if = "Option::is_none")]
        folder_name: Option<String>,
        files: Vec<RapidPreviewFile>,
        #[serde(skip_serializing_if = "Option::is_none")]
        total_points: Option<u32>,
        total_bytes: u64,
    },
    Share {
        url: String,
    },
    Direct {
        url: String,
    },
}

/// A `TMDb` title: `movie`, `tv` or `anime`.
#[derive(Debug, Clone, Deserialize)]
pub struct MediaRef {
    pub kind: String,
    pub tmdb_id: i64,
    /// The media request it is fetched for.
    #[serde(default)]
    pub request: Option<Uuid>,
}

/// What became of a taken release.
#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TakeOutcome {
    /// A 115 share for the browser to receive or ingest with `account_id`.
    Share {
        account_id: Uuid,
        link: String,
        receive_code: Option<String>,
    },
    /// Handed to the downloader named `downloader`.
    Download { downloader: String },
    /// Queued as a background 115 rapid-upload job with remote signing.
    Rapid { job_id: Uuid, file_count: usize },
}

/// The names a work is searched by, the original one first.
pub(crate) fn search_names(original_title: Option<&str>, title: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in original_title.into_iter().chain([title]) {
        let t = t.trim();
        if !t.is_empty() && !out.iter().any(|k| k == t) {
            out.push(t.to_owned());
        }
    }
    out
}

/// A site that withholds the link lists releases under the work's `TMDb` id, so searching it by
/// another name finds nothing new.
fn listed_by_id(found: &[ResourceCandidate]) -> bool {
    found
        .iter()
        .any(|c| c.link.is_none() && c.share_code.is_none())
}

/// What `inst` finds under all of `names`, and why it failed if it did. Fansubs post under either
/// name of a work, seldom under both. Only the first search carries the ids in `q`.
pub(crate) async fn search_by_names(
    state: &AppState,
    inst: &PluginInstanceRecord,
    q: ResourceQuery,
    names: &[String],
) -> (Vec<ResourceCandidate>, Option<String>) {
    let mut found = Vec::new();
    let mut q = q;
    for name in names {
        q.keyword.clone_from(name);
        match state.plugin_runtime.search(inst, &q).await {
            Ok(list) => found.extend(list),
            Err(err) => return (found, Some(err.to_string())),
        }
        if listed_by_id(&found) {
            break;
        }
        q.tmdb_id = None;
    }
    (found, None)
}

fn names_title(q: &MediaQuery, release: &str) -> bool {
    let mut parsed = parse_media_filename(release, None, None);
    if parsed.season.is_some() && parsed.episodes.is_empty() {
        let cut: Vec<&str> = parsed
            .title
            .split_whitespace()
            .take_while(|t| !is_season_token(t))
            .collect();
        if !cut.is_empty() {
            parsed.title = cut.join(" ");
        }
    }
    let mut titles = vec![q.title.as_str()];
    if let Some(orig) = q.original_title.as_deref() {
        titles.push(orig);
    }
    if !release_names_title(&parsed, &titles) {
        return false;
    }
    match (q.kind.as_str(), q.year, parsed.year) {
        ("movie", Some(want), Some(got)) => (i32::from(want) - i32::from(got)).abs() <= 1,
        _ => true,
    }
}

async fn search_one(
    state: &AppState,
    Channel { inst, config }: &Channel,
    q: &MediaQuery,
    names: &[String],
) -> SourceResults {
    let rq = ResourceQuery {
        kind: Some(q.kind.clone()),
        tmdb_id: q.tmdb_id.filter(|id| *id > 0).map(|id| id.to_string()),
        season: q.season.filter(|_| q.kind == "tv"),
        ..ResourceQuery::default()
    };
    let (found, error) = search_by_names(state, inst, rq, names).await;
    let mut seen = HashSet::new();
    let mut releases: Vec<FoundRelease> = found
        .into_iter()
        .filter(|c| {
            seen.insert(
                c.info_hash
                    .clone()
                    .or_else(|| c.share_code.clone())
                    .or_else(|| c.link.clone())
                    .unwrap_or_else(|| c.id.clone()),
            )
        })
        .map(|c| FoundRelease {
            matched: names_title(q, &c.title),
            candidate: c,
        })
        .collect();
    releases.sort_by_key(|r| !r.matched);
    SourceResults {
        instance_id: inst.id,
        name: inst.display_name.clone(),
        unit: config.unit.clone(),
        releases,
        error,
    }
}

/// Every enabled search plugin, preferred channels first.
pub async fn search_sources(state: &AppState) -> Result<Vec<PluginInstanceRecord>, String> {
    let channels = Channels::load(state).await?;
    Ok(channels.list.into_iter().map(|c| c.inst).collect())
}

/// Asks every enabled search plugin, or only `source`, about `q` at the same time.
pub async fn search_media(
    state: &AppState,
    q: &MediaQuery,
    source: Option<Uuid>,
) -> Result<Vec<SourceResults>, String> {
    let mut searchers = Channels::load(state).await?.list;
    if searchers.is_empty() {
        return Err("没有开启的搜索插件".to_owned());
    }
    if let Some(source) = source {
        searchers.retain(|c| c.inst.id == source);
        if searchers.is_empty() {
            return Err("这个搜索插件已关闭".to_owned());
        }
    }
    let names = search_names(q.original_title.as_deref(), &q.title);
    if names.is_empty() {
        return Err("缺少片名".to_owned());
    }
    Ok(join_all(
        searchers
            .iter()
            .map(|channel| search_one(state, channel, q, &names)),
    )
    .await)
}

async fn share_outcome(
    state: &AppState,
    share_code: String,
    receive_code: Option<String>,
) -> Result<TakeOutcome, String> {
    let account_id = workspace_account(state).await?;
    let link = match &receive_code {
        Some(pass) => format!("https://115cdn.com/s/{share_code}?password={pass}"),
        None => format!("https://115cdn.com/s/{share_code}"),
    };
    Ok(TakeOutcome::Share {
        account_id,
        link,
        receive_code,
    })
}

async fn take_rapid_plan(
    state: &AppState,
    inst: &PluginInstanceRecord,
    req: &TakeRequest,
    plan: crate::rapid_ingest::RapidTransferPlan,
) -> Result<TakeOutcome, String> {
    let c = &req.candidate;
    let (account_id, pending_cid_str) = pending_target(state).await?;
    let pending_cid = pending_cid_str
        .parse::<u64>()
        .map_err(|_| "待整理目录无效".to_owned())?;
    let file_count = plan.files.len();
    let serves = match &req.media {
        Some(m) if m.tmdb_id > 0 => served_by(state, m.tmdb_id, &m.kind, c).await,
        _ => None,
    };
    let acq_id = if let Some((sub_id, season, episodes)) = serves {
        let target = json!({ "account_id": account_id, "save_cid": pending_cid_str });
        let params = NewAcquisitionParams {
            subscription_id: Some(sub_id),
            media_item_id: None,
            season,
            episodes: &episodes,
            release_name: &c.title,
            size_bytes: c.size_bytes.and_then(|s| i64::try_from(s).ok()),
            link: &format!("{}:{}", inst.plugin_id, c.id),
            info_hash: None,
            score: None,
            source: c.source.as_deref(),
            downloader_plugin_id: RAPID_DOWNLOADER,
            downloader_instance_id: None,
            task_id: None,
            target: &target,
        };
        Some(
            AcquisitionRepo::create(state.db.pool(), &params)
                .await
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let cost = plan
        .files
        .iter()
        .filter_map(|f| f.points)
        .fold(0, u32::saturating_add);
    let job_label = if file_count == 1 {
        plan.files[0].file_name.clone()
    } else {
        c.title.clone()
    };
    let job = match enqueue_rapid_transfer(
        state,
        inst,
        account_id,
        pending_cid,
        &job_label,
        acq_id,
        plan,
    )
    .await
    {
        Ok(job) => job,
        Err(err) => {
            if let Some(id) = acq_id {
                let _ = AcquisitionRepo::finish(state.db.pool(), id, "failed", Some(&err)).await;
            }
            return Err(err);
        }
    };
    let work = work_of(req);
    let purchase = Purchase {
        cost,
        work: work.as_deref(),
    };
    if let Err(err) = book(state, inst, &c.title, purchase).await {
        tracing::warn!(error = %err, "points of a rapid upload not booked");
    }
    if acq_id.is_some() {
        state
            .event_bus
            .publish_admin("acquisition.updated", json!({ "submitted": 1 }));
    }
    Ok(TakeOutcome::Rapid {
        job_id: job.id,
        file_count,
    })
}

enum ResolvedCandidate {
    Share {
        share_code: String,
        receive_code: Option<String>,
    },
    Rapid(crate::rapid_ingest::RapidTransferPlan),
    Link(String),
}

async fn resolve_candidate(
    state: &AppState,
    req: &TakeRequest,
    require_pending: bool,
) -> Result<(PluginInstanceRecord, ResolvedCandidate), String> {
    let inst = search_sources(state)
        .await?
        .into_iter()
        .find(|i| i.id == req.instance_id)
        .ok_or_else(|| "这个搜索插件已关闭".to_owned())?;
    let c = &req.candidate;

    if let Some(code) = c.share_code.as_deref() {
        let receive = c
            .link
            .as_deref()
            .and_then(p115_client::parse_share_link)
            .filter(|p| p.share_code.eq_ignore_ascii_case(code))
            .and_then(|p| p.receive_code);
        return Ok((
            inst,
            ResolvedCandidate::Share {
                share_code: code.to_ascii_lowercase(),
                receive_code: receive,
            },
        ));
    }

    let mut link = c.link.clone().unwrap_or_default();
    let is_rapid_hint =
        c.extra.get("delivery").and_then(serde_json::Value::as_str) == Some("p115_rapid");
    if require_pending && is_rapid_hint {
        let _ = pending_target(state).await?;
    }
    if !link.starts_with("magnet:") && p115_client::parse_share_link(&link).is_none() {
        let work = work_of(req);
        let purchase = Purchase {
            // A rapid upload is charged when it is sent.
            cost: if is_rapid_hint {
                0
            } else {
                unlock_cost(c).unwrap_or(0)
            },
            work: work.as_deref(),
        };
        let out = resolve_link(state, &inst, c, purchase)
            .await
            .map_err(ResolveError::into_message)?;
        if let Some(plan) = parse_rapid_plan(&out)? {
            return Ok((inst, ResolvedCandidate::Rapid(plan)));
        }
        out.trim().clone_into(&mut link);
    }

    Ok((inst, ResolvedCandidate::Link(link)))
}

/// The searched work in the points ledger.
fn work_of(req: &TakeRequest) -> Option<String> {
    let media = req.media.as_ref().filter(|m| m.tmdb_id > 0)?;
    Some(work_key("tmdb", &media.kind, &media.tmdb_id.to_string()))
}

fn format_share_url(share_code: &str, receive_code: Option<&str>) -> String {
    match receive_code {
        Some(pass) => format!("https://115cdn.com/s/{share_code}?password={pass}"),
        None => format!("https://115cdn.com/s/{share_code}"),
    }
}

/// Resolves a candidate without starting any transfer so the UI can let users pick episodes.
pub async fn preview_rapid_plan(
    state: &AppState,
    req: &TakeRequest,
) -> Result<RapidPreviewResponse, String> {
    let (_, resolved) = resolve_candidate(state, req, false).await?;
    match resolved {
        ResolvedCandidate::Rapid(plan) => {
            let total_bytes = plan
                .files
                .iter()
                .fold(0_u64, |acc, f| acc.saturating_add(f.size_bytes));
            let has_points = plan.files.iter().any(|f| f.points.is_some());
            let total_points = has_points.then(|| {
                plan.files
                    .iter()
                    .filter_map(|f| f.points)
                    .fold(0_u32, u32::saturating_add)
            });
            let files = plan
                .files
                .into_iter()
                .map(|f| RapidPreviewFile {
                    file_name: f.file_name,
                    sha1: f.sha1,
                    size_bytes: f.size_bytes,
                    episode_number: f.episode_number,
                    points: f.points,
                })
                .collect();
            Ok(RapidPreviewResponse::Rapid {
                folder_name: plan.folder_name,
                files,
                total_points,
                total_bytes,
            })
        }
        ResolvedCandidate::Share {
            share_code,
            receive_code,
        } => Ok(RapidPreviewResponse::Share {
            url: format_share_url(&share_code, receive_code.as_deref()),
        }),
        ResolvedCandidate::Link(link) => {
            if let Some(share) = p115_client::parse_share_link(&link) {
                Ok(RapidPreviewResponse::Share {
                    url: format_share_url(&share.share_code, share.receive_code.as_deref()),
                })
            } else {
                Ok(RapidPreviewResponse::Direct { url: link })
            }
        }
    }
}

/// Takes one release found by `search_media`: plugins that hand out links only on request
/// (paid shares, torrent pages) do so in their `resolve` action. A media request it is for is
/// then in progress; a share still has to be taken.
pub async fn take_release(state: &AppState, req: &TakeRequest) -> Result<TakeOutcome, String> {
    let request = match req.media.as_ref().and_then(|m| m.request) {
        Some(id) => RequestRepo::find(state.db.pool(), id)
            .await
            .map_err(|e| e.to_string())?,
        None => None,
    };
    let work = request.as_ref().and_then(requests::chosen_work);
    let outcome = take(state, req, work.as_ref()).await?;
    if let Some(r) = request {
        let activity = match &outcome {
            TakeOutcome::Share { .. } => return Ok(outcome),
            TakeOutcome::Download { downloader } => format!("已交给 {downloader} 下载"),
            TakeOutcome::Rapid { .. } => "正在秒传到网盘".to_owned(),
        };
        requests::release_taken(state, r.id, &activity).await;
    }
    Ok(outcome)
}

async fn take(
    state: &AppState,
    req: &TakeRequest,
    work: Option<&ChosenWork>,
) -> Result<TakeOutcome, String> {
    let (inst, resolved) = resolve_candidate(state, req, true).await?;
    let c = &req.candidate;
    let link = match resolved {
        ResolvedCandidate::Share {
            share_code,
            receive_code,
        } => return share_outcome(state, share_code, receive_code).await,
        ResolvedCandidate::Rapid(plan) => {
            let plan = if req.selected_files.is_empty() {
                plan
            } else {
                plan.filter_selected(&req.selected_files)?
            };
            return take_rapid_plan(state, &inst, req, plan).await;
        }
        ResolvedCandidate::Link(link) => link,
    };

    if !link.starts_with("magnet:") {
        let share = p115_client::parse_share_link(&link)
            .ok_or_else(|| "没能取得磁力链接或 115 分享链接".to_owned())?;
        return share_outcome(state, share.share_code, share.receive_code).await;
    }

    let info_hash = c.info_hash.clone().or_else(|| magnet_hash(&link));
    let serves = match &req.media {
        Some(m) if m.tmdb_id > 0 => served_by(state, m.tmdb_id, &m.kind, c).await,
        _ => None,
    };
    let (subscription_id, season, episodes) = match serves {
        Some((id, season, episodes)) => (Some(id), season, episodes),
        None => (None, req.season, Vec::new()),
    };
    let release = ReleaseLink {
        link: &link,
        shown_link: c.link.as_deref().filter(|l| !l.is_empty()),
        title: &c.title,
        size_bytes: c.size_bytes,
        info_hash: info_hash.as_deref(),
        source: c.source.as_deref(),
        subscription_id,
        season,
        episodes: &episodes,
        work,
    };
    let downloader = download_link(state, &release, false).await?;
    Ok(TakeOutcome::Download { downloader })
}

/// A magnet (or other downloader link) about to be downloaded.
pub(crate) struct ReleaseLink<'a> {
    pub link: &'a str,
    /// Link recorded with the download, when it differs from `link` (a torrent page).
    pub shown_link: Option<&'a str>,
    pub title: &'a str,
    pub size_bytes: Option<u64>,
    pub info_hash: Option<&'a str>,
    pub source: Option<&'a str>,
    pub subscription_id: Option<Uuid>,
    pub season: Option<i32>,
    pub episodes: &'a [i32],
    /// What it is, when known: it is then downloaded into a folder named after it.
    pub work: Option<&'a ChosenWork>,
}

/// Hands `release` to a downloader and records it, so the tracker organizes the finished
/// download into the library. `prefer_offline` picks the 115 cloud download when it is on.
/// Returns the downloader's name.
pub(crate) async fn download_link(
    state: &AppState,
    release: &ReleaseLink<'_>,
    prefer_offline: bool,
) -> Result<String, String> {
    let dl = if prefer_offline {
        match pick_offline115(state).await? {
            Some(dl) => dl,
            None => pick_downloader(state)
                .await?
                .ok_or_else(|| "请先在插件中心开启「115 离线下载」".to_owned())?,
        }
    } else {
        pick_downloader(state)
            .await?
            .ok_or_else(|| "没有开启的下载插件".to_owned())?
    };
    let mut dl = dl;
    if let (
        Some(work),
        Downloader::Offline115 {
            account_id,
            save_cid,
            ..
        },
    ) = (release.work, &mut dl)
    {
        *save_cid = work_folder(state, *account_id, save_cid, work)
            .await
            .map_err(|e| e.to_string())?;
    }
    let folder = release
        .work
        .map(ChosenWork::folder_name)
        .unwrap_or_default();
    let task = submit(state, &dl, release.link, &folder).await;
    let dl_inst = dl.instance();
    let mut target = dl.target();
    if let (Some(work), Downloader::Offline115 { .. }) = (release.work, &dl) {
        target["work"] = json!(work);
    }
    let params = NewAcquisitionParams {
        subscription_id: release.subscription_id,
        media_item_id: None,
        season: release.season,
        episodes: release.episodes,
        release_name: release.title,
        size_bytes: release.size_bytes.and_then(|s| i64::try_from(s).ok()),
        link: release.shown_link.unwrap_or(release.link),
        info_hash: release.info_hash,
        score: None,
        source: release.source,
        downloader_plugin_id: &dl_inst.plugin_id,
        downloader_instance_id: Some(dl_inst.id),
        task_id: task.as_ref().ok().map(String::as_str),
        target: &target,
    };
    let pool = state.db.pool();
    let id = AcquisitionRepo::create(pool, &params)
        .await
        .map_err(|e| e.to_string())?;
    match task {
        Ok(_) => {
            state
                .event_bus
                .publish_admin("acquisition.updated", json!({ "submitted": 1 }));
            Ok(dl_inst.display_name.clone())
        }
        Err(err) => {
            let _ = AcquisitionRepo::finish(pool, id, "failed", Some(&err)).await;
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn movie() -> MediaQuery {
        MediaQuery {
            kind: "movie".to_owned(),
            tmdb_id: Some(687_163),
            title: "挽救计划".to_owned(),
            original_title: Some("Project Hail Mary".to_owned()),
            year: Some(2026),
            season: None,
        }
    }

    #[test]
    fn names_prefer_original_title_without_duplicates() {
        assert_eq!(
            search_names(Some("Project Hail Mary"), "挽救计划"),
            ["Project Hail Mary", "挽救计划"]
        );
        assert_eq!(search_names(Some(" 挽救计划 "), "挽救计划"), ["挽救计划"]);
    }

    #[test]
    fn only_withheld_links_end_the_search_early() {
        let release = |link: Option<&str>| -> ResourceCandidate {
            serde_json::from_value(json!({ "id": "1", "title": "x", "link": link })).unwrap()
        };
        assert!(!listed_by_id(&[release(Some("magnet:?xt=urn:btih:00"))]));
        assert!(listed_by_id(&[release(None)]));
    }

    #[test]
    fn release_names_are_matched_by_title_and_year() {
        let q = movie();
        assert!(names_title(
            &q,
            "Project.Hail.Mary.2026.2160p.UHD.BluRay.REMUX-FGT"
        ));
        assert!(!names_title(&q, "Project.Hail.Mary.2011.1080p.WEB-DL"));
        assert!(!names_title(&q, "The.Martian.2015.2160p.UHD.BluRay"));
    }
}
