//! Media requests: someone asks for a film or a season, an administrator decides, and the
//! request ends when the library has it, wherever the files came from.
//!
//! Approving subscribes to the title as the administrator would, so the resource channels are
//! searched and paid within their limits. An administrator can also hand in a link found
//! elsewhere, which spends nothing.

use std::collections::HashSet;

use meridian_core::UserRole;
use meridian_db::{
    AcquisitionRepo, DiscoverRepo, MediaRequestRecord, NewAcquisitionParams, NewMediaRequestParams,
    RequestRepo, SubscriptionRecord, UserRepo, WantedWork,
};
use meridian_media::{ChosenWork, MediaError, ScrapedMediaDetails};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::acquisition::{SHARE_DOWNLOADER, magnet_hash, pending_target, workspace_account};
use crate::assistant::flow::{download_links, ed2k_size, link_name, share_link};
use crate::cloud_drive;
use crate::error::ApiError;
use crate::resource_search::{ReleaseLink, download_link};
use crate::routes::discover::{
    CreateSubscriptionRequest, aired_episodes, latest_season, subscribe_title,
};
use crate::routes::shares::{
    ShareIngestRequest, ShareReceiveRequest, share_root_ids, start_share_ingest,
    start_share_receive,
};
use crate::share_patrol::share_direct_settings;
use crate::state::AppState;

/// Undecided requests one person may have.
const MAX_PENDING: i64 = 100;
const MAX_SEASONS: usize = 30;
const MAX_TEXT_CHARS: usize = 500;
const MAX_LINKS: usize = 10;
const UNKNOWN_LINK: &str = "没有认出链接，支持 115 和已接入网盘的分享链接、磁力链、ed2k";

/// What somebody asks for.
#[derive(Debug, Clone, Deserialize)]
pub struct NewRequest {
    pub tmdb_id: u64,
    /// `movie`, `tv` or `anime`.
    pub media_kind: String,
    /// One request each; the latest season when empty. Ignored for a film.
    #[serde(default)]
    pub seasons: Vec<i32>,
    pub note: Option<String>,
}

/// A link an administrator found for a request.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RequestLink {
    /// A share link of 115 or of a plugin's drive, or magnet and ed2k links; other text around
    /// them is ignored.
    pub link: String,
    pub receive_code: Option<String>,
    /// Play a 115 share directly instead of saving it.
    #[serde(default)]
    pub direct: bool,
    /// Folder of the share `file_ids` are in.
    pub cid: Option<String>,
    pub dir_name: Option<String>,
    /// Everything when empty.
    #[serde(default)]
    pub file_ids: Vec<String>,
}

/// A note or reply as it is stored: trimmed and bounded, `None` when nothing is left.
#[must_use]
pub fn clean_text(raw: Option<&str>) -> Option<String> {
    let text: String = raw?.trim().chars().take(MAX_TEXT_CHARS).collect();
    (!text.is_empty()).then_some(text)
}

/// `第 2 季`, or `特别篇` for the specials.
#[must_use]
pub fn season_name(season: i32) -> String {
    match season {
        0 => "特别篇".to_owned(),
        n => format!("第 {n} 季"),
    }
}

/// `《片名》` or `《片名》第 2 季`.
#[must_use]
pub fn label(title: &str, season: Option<i32>) -> String {
    format!("《{title}》{}", season.map(season_name).unwrap_or_default())
}

fn wanted(r: &MediaRequestRecord) -> WantedWork {
    WantedWork {
        media_source: r.media_source.clone(),
        media_external_id: r.media_external_id.clone(),
        is_movie: r.is_movie(),
        season: r.season,
    }
}

/// What files fetched for `r` are identified as.
pub(crate) fn chosen_work(r: &MediaRequestRecord) -> Option<ChosenWork> {
    (r.media_source == "tmdb").then(|| {
        Some(ChosenWork {
            tmdb_id: r.media_external_id.parse().ok()?,
            title: r.title.clone(),
            year: r.release_year,
            movie: r.is_movie(),
            season: r.season,
        })
    })?
}

/// Whether the library has the film, or every aired episode of the season. `None` when `TMDb`
/// cannot say, so nothing is concluded from it.
async fn held(state: &AppState, work: &WantedWork) -> Option<bool> {
    let pool = state.db.pool();
    let (source, ext) = (&work.media_source, &work.media_external_id);
    if work.is_movie {
        return DiscoverRepo::movie_in_library(pool, source, ext).await.ok();
    }
    let season = work.season?;
    let indexed: HashSet<i32> =
        DiscoverRepo::list_indexed_episode_numbers(pool, source, ext, season)
            .await
            .ok()?
            .into_iter()
            .collect();
    if indexed.is_empty() {
        return Some(false);
    }
    let aired = aired_episodes(state, ext, season).await?;
    Some(!aired.is_empty() && aired.is_subset(&indexed))
}

fn publish(state: &AppState, r: &MediaRequestRecord) {
    state.event_bus.publish_user(
        "request.updated",
        r.requester_id,
        json!({ "request_id": r.id, "status": r.status }),
    );
}

/// Tells open pages that a request changed or is gone.
pub fn publish_change(state: &AppState, id: Uuid, requester: Uuid) {
    state
        .event_bus
        .publish_user("request.updated", requester, json!({ "request_id": id }));
}

async fn settle_work(state: &AppState, work: &WantedWork) -> Result<usize, meridian_db::DbError> {
    if held(state, work).await != Some(true) {
        return Ok(0);
    }
    let done = RequestRepo::fulfill(state.db.pool(), work).await?;
    for r in &done {
        publish(state, r);
    }
    Ok(done.len())
}

/// Ends every open request the library can now answer.
pub async fn settle(state: &AppState) -> Result<usize, meridian_db::DbError> {
    let mut done = 0;
    for work in RequestRepo::wanted_works(state.db.pool()).await? {
        done += settle_work(state, &work).await?;
    }
    Ok(done)
}

async fn load(
    state: &AppState,
    id: Uuid,
    request_id: &str,
) -> Result<MediaRequestRecord, ApiError> {
    RequestRepo::find(state.db.pool(), id)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?
        .ok_or_else(|| ApiError::not_found("这条求片已经不在了", request_id))
}

fn already_held(what: &str, request_id: &str) -> ApiError {
    ApiError::conflict(
        "ALREADY_IN_LIBRARY",
        format!("{what}已经在媒体库里了"),
        request_id,
    )
}

/// The title as `TMDb` knows it: what administrators decide on is not taken from the requester.
async fn details_of(
    state: &AppState,
    ask: &NewRequest,
    request_id: &str,
) -> Result<ScrapedMediaDetails, ApiError> {
    let media_err = |err: MediaError| ApiError::from_media(&err, request_id);
    let client = state
        .media_pipeline
        .build_tmdb_client()
        .await
        .map_err(media_err)?;
    if ask.media_kind == "movie" {
        client.movie_details(ask.tmdb_id).await
    } else {
        client.tv_details(ask.tmdb_id).await
    }
    .map_err(media_err)
}

/// The seasons asked for, each `None` for a film.
fn seasons_of(
    ask: &NewRequest,
    details: &ScrapedMediaDetails,
) -> Result<Vec<Option<i32>>, &'static str> {
    if ask.media_kind == "movie" {
        return Ok(vec![None]);
    }
    let known: Vec<i32> = details.seasons.iter().map(|s| s.season_number).collect();
    if ask.seasons.is_empty() {
        let latest = details
            .seasons
            .iter()
            .filter(|s| s.season_number > 0 && s.episode_count > 0)
            .map(|s| s.season_number)
            .max();
        return Ok(vec![Some(latest.unwrap_or(1))]);
    }
    let mut seasons = ask.seasons.clone();
    seasons.sort_unstable();
    seasons.dedup();
    if seasons.len() > MAX_SEASONS || seasons.iter().any(|s| !known.contains(s)) {
        return Err("选择的季不存在");
    }
    Ok(seasons.into_iter().map(Some).collect())
}

/// Files the requests `ask` stands for in the name of `requester`, leaving out seasons the
/// library has or the person already asked for.
pub async fn create(
    state: &AppState,
    requester: (Uuid, &str),
    ask: &NewRequest,
    request_id: &str,
) -> Result<Vec<MediaRequestRecord>, ApiError> {
    let invalid = |detail: &str| ApiError::bad_request("INVALID_MEDIA_REQUEST", detail, request_id);
    if ask.tmdb_id == 0 || !matches!(ask.media_kind.as_str(), "movie" | "tv" | "anime") {
        return Err(invalid("请提供有效的影片"));
    }
    let pool = state.db.pool();
    let db_err = |err| ApiError::from_db(&err, request_id);
    let counts = RequestRepo::counts(pool, Some(requester.0))
        .await
        .map_err(db_err)?;
    if counts.pending >= MAX_PENDING {
        return Err(ApiError::conflict(
            "TOO_MANY_REQUESTS",
            "还有太多求片没有处理，请等管理员处理后再提交",
            request_id,
        ));
    }
    let details = details_of(state, ask, request_id).await?;
    let ext_id = ask.tmdb_id.to_string();
    let note = clean_text(ask.note.as_deref());
    let mut created = Vec::new();
    let mut in_library = 0;
    for season in seasons_of(ask, &details).map_err(invalid)? {
        let work = WantedWork {
            media_source: "tmdb".to_owned(),
            media_external_id: ext_id.clone(),
            is_movie: ask.media_kind == "movie",
            season,
        };
        if held(state, &work).await == Some(true) {
            in_library += 1;
            continue;
        }
        let params = NewMediaRequestParams {
            requester_id: requester.0,
            media_source: "tmdb",
            media_external_id: &ext_id,
            media_kind: &ask.media_kind,
            title: &details.title,
            original_title: details.original_title.as_deref(),
            release_year: details.release_year.and_then(|y| i16::try_from(y).ok()),
            poster_path: details.poster_path.as_deref(),
            season,
            note: note.as_deref(),
        };
        if let Some(id) = RequestRepo::create(pool, &params).await.map_err(db_err)? {
            created.push(load(state, id, request_id).await?);
        }
    }
    let Some(first) = created.first() else {
        return Err(if in_library > 0 {
            already_held(&format!("《{}》", details.title), request_id)
        } else {
            ApiError::conflict("ALREADY_REQUESTED", "已经求过这部片了", request_id)
        });
    };
    state.event_bus.publish_user(
        "request.created",
        requester.0,
        json!({
            "request_ids": created.iter().map(|r| r.id).collect::<Vec<_>>(),
            "requester": requester.1,
            "media_kind": first.media_kind,
            "title": first.title,
            "year": first.release_year,
            "poster_path": first.poster_path,
            "seasons": created.iter().filter_map(|r| r.season).collect::<Vec<_>>(),
            "note": first.note,
        }),
    );
    Ok(created)
}

/// Seasons are settled before anything is fetched: requests from before seasons were asked for
/// mean the latest one.
async fn with_season(
    state: &AppState,
    r: MediaRequestRecord,
    request_id: &str,
) -> Result<MediaRequestRecord, ApiError> {
    if r.is_movie() || r.season.is_some() {
        return Ok(r);
    }
    let season = latest_season(state, r.media_external_id.parse().unwrap_or(0)).await;
    RequestRepo::edit(
        state.db.pool(),
        r.id,
        Some(season),
        r.note.as_deref(),
        r.reply.as_deref(),
    )
    .await
    .map_err(|err| ApiError::from_db(&err, request_id))?;
    load(state, r.id, request_id).await
}

/// A request something can still be fetched for.
async fn undone(
    state: &AppState,
    id: Uuid,
    request_id: &str,
) -> Result<MediaRequestRecord, ApiError> {
    let r = with_season(state, load(state, id, request_id).await?, request_id).await?;
    if r.status == "fulfilled" {
        return Err(already_held(&label(&r.title, r.season), request_id));
    }
    Ok(r)
}

/// Marks `r`, and what others asked for the same, as being fetched.
async fn in_progress(
    state: &AppState,
    r: &MediaRequestRecord,
    reviewer: Option<Uuid>,
    subscription_id: Option<Uuid>,
    activity: Option<&str>,
    request_id: &str,
) -> Result<MediaRequestRecord, ApiError> {
    let pool = state.db.pool();
    let db_err = |err| ApiError::from_db(&err, request_id);
    let ids = RequestRepo::approve(pool, r.id, reviewer, subscription_id, activity)
        .await
        .map_err(db_err)?;
    for id in ids {
        if let Some(changed) = RequestRepo::find(pool, id).await.map_err(db_err)? {
            publish(state, &changed);
        }
    }
    settle_work(state, &wanted(r)).await.map_err(db_err)?;
    load(state, r.id, request_id).await
}

/// Approves a request: subscribes `admin` to it, which searches the channels and spends their
/// points within the limits, as for a subscription of their own.
pub async fn approve(
    state: &AppState,
    admin: Uuid,
    id: Uuid,
    request_id: &str,
) -> Result<MediaRequestRecord, ApiError> {
    let r = undone(state, id, request_id).await?;
    let payload = CreateSubscriptionRequest {
        tmdb_id: r.media_external_id.parse().unwrap_or(0),
        media_kind: r.media_kind.clone(),
        title: r.title.clone(),
        original_title: r.original_title.clone(),
        release_year: r.release_year,
        poster_path: r.poster_path.clone(),
        overview: None,
        target_season: r.season,
    };
    let (sub, _) = subscribe_title(state, admin, payload, request_id).await?;
    in_progress(state, &r, Some(admin), Some(sub.id), None, request_id).await
}

/// Turns a request down, or makes a decided one undecided again.
pub async fn decide(
    state: &AppState,
    admin: Uuid,
    id: Uuid,
    status: &str,
    reply: Option<&str>,
    request_id: &str,
) -> Result<MediaRequestRecord, ApiError> {
    let r = load(state, id, request_id).await?;
    if status != "fulfilled" && r.subscription_id.is_some() {
        return Err(ApiError::conflict(
            "REQUEST_SUBSCRIBED",
            "正在按订阅自动找资源，请先取消对应的订阅",
            request_id,
        ));
    }
    RequestRepo::set_status(
        state.db.pool(),
        id,
        admin,
        status,
        clean_text(reply).as_deref(),
    )
    .await
    .map_err(|err| ApiError::from_db(&err, request_id))?;
    let r = load(state, id, request_id).await?;
    publish(state, &r);
    Ok(r)
}

/// The subscription looking for the same film or season, whoever made it.
async fn subscription_of(state: &AppState, r: &MediaRequestRecord) -> Option<SubscriptionRecord> {
    let pool = state.db.pool();
    let ids = DiscoverRepo::subscription_ids_by_external(
        pool,
        &r.media_source,
        std::slice::from_ref(&r.media_external_id),
    )
    .await
    .ok()?;
    for (_, id) in ids {
        if let Ok(Some(sub)) = DiscoverRepo::find_subscription_by_id(pool, id).await
            && (sub.media_kind == "movie") == r.is_movie()
            && (r.is_movie() || sub.target_season.unwrap_or(1) == r.season.unwrap_or(1))
        {
            return Some(sub);
        }
    }
    None
}

/// Records a share taken for `sub`, so automatic downloads do not pay for the same thing while
/// it is being organized.
async fn record_share(state: &AppState, sub: &SubscriptionRecord, r: &MediaRequestRecord) {
    let pool = state.db.pool();
    let params = NewAcquisitionParams {
        subscription_id: Some(sub.id),
        media_item_id: None,
        season: r.season,
        episodes: &sub.missing_episodes,
        release_name: &label(&r.title, r.season),
        size_bytes: None,
        link: "",
        info_hash: None,
        score: None,
        source: Some("求片"),
        downloader_plugin_id: SHARE_DOWNLOADER,
        downloader_instance_id: None,
        task_id: None,
        target: &Value::Null,
    };
    let recorded = match AcquisitionRepo::create(pool, &params).await {
        Ok(id) => AcquisitionRepo::finish(pool, id, "done", None).await,
        Err(err) => Err(err),
    };
    if let Err(err) = recorded {
        tracing::warn!(error = %err, "share taken for a request not recorded");
    }
}

/// Fetches a request from a link an administrator found elsewhere. The files are identified as
/// the requested title whatever they are called.
pub async fn ingest_link(
    state: &AppState,
    admin: Option<Uuid>,
    id: Uuid,
    link: RequestLink,
    request_id: &str,
) -> Result<MediaRequestRecord, ApiError> {
    let invalid = |detail: String| ApiError::bad_request("REQUEST_LINK_FAILED", detail, request_id);
    let r = undone(state, id, request_id).await?;
    let work = chosen_work(&r);
    let sub = subscription_of(state, &r).await;

    let downloads = download_links(&link.link);
    let activity = if downloads.is_empty() {
        let activity = take_share(state, link, work, request_id).await?;
        if let Some(sub) = &sub {
            record_share(state, sub, &r).await;
        }
        activity.to_owned()
    } else {
        let mut taken: Result<String, String> = Err("没有可下载的链接".to_owned());
        for link in downloads.iter().take(MAX_LINKS) {
            let name = link_name(link);
            let hash = magnet_hash(link);
            let release = ReleaseLink {
                link,
                shown_link: None,
                title: &name,
                size_bytes: ed2k_size(link),
                info_hash: hash.as_deref(),
                source: Some("求片"),
                subscription_id: sub.as_ref().map(|s| s.id),
                season: r.season,
                episodes: sub.as_ref().map_or(&[], |s| s.missing_episodes.as_slice()),
                work: work.as_ref(),
            };
            let sent = download_link(state, &release, true).await;
            if sent.is_ok() || taken.is_err() {
                taken = sent;
            }
        }
        let downloader = taken.map_err(invalid)?;
        format!("已交给 {downloader} 下载")
    };
    let sub_id = sub.map(|s| s.id);
    in_progress(state, &r, admin, sub_id, Some(&activity), request_id).await
}

/// What a pasted text links to, so the page can list a share before anything is taken.
#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LinkSource {
    /// A share, read with `account_id`; `direct` when it can be played without saving it.
    Share { account_id: Uuid, direct: bool },
    /// Magnet and ed2k links.
    Download { count: usize },
}

pub async fn link_source(state: &AppState, text: &str) -> Result<LinkSource, String> {
    let count = download_links(text).len();
    if count > 0 {
        return Ok(LinkSource::Download { count });
    }
    if share_link(text).is_some() {
        return Ok(LinkSource::Share {
            account_id: workspace_account(state).await?,
            direct: share_direct_settings(state).await.is_ok_and(|s| s.enabled),
        });
    }
    match cloud_drive::share_drive(state, text).await? {
        Some(drive) => Ok(LinkSource::Share {
            account_id: drive.account_id,
            direct: false,
        }),
        None => Err(UNKNOWN_LINK.to_owned()),
    }
}

/// Saves a share, or indexes it for direct play; returns what was done.
async fn take_share(
    state: &AppState,
    link: RequestLink,
    work: Option<ChosenWork>,
    request_id: &str,
) -> Result<&'static str, ApiError> {
    const SAVED: &str = "已转存到网盘，等待整理入库";
    let invalid = |detail: String| ApiError::bad_request("REQUEST_LINK_FAILED", detail, request_id);
    let clean = |raw: Option<String>| raw.filter(|s| !s.trim().is_empty());
    let (url, receive_code, (account_id, target_cid)) = if let Some(share) = share_link(&link.link)
    {
        let url = format!("https://115cdn.com/s/{}", share.share_code);
        let code = clean(link.receive_code).or(share.receive_code);
        if link.direct {
            let account_id = workspace_account(state).await.map_err(invalid)?;
            let req = ShareIngestRequest {
                account_id,
                link: url,
                receive_code: code,
                cid: link.cid,
                dir_name: link.dir_name,
                file_ids: link.file_ids,
                work,
            };
            let outcome = start_share_ingest(state, req, request_id).await?;
            return Ok(if outcome.saved {
                SAVED
            } else {
                "正在分享直连入库"
            });
        }
        (url, code, pending_target(state).await.map_err(invalid)?)
    } else if let Some(drive) = cloud_drive::share_drive(state, &link.link)
        .await
        .map_err(invalid)?
    {
        // The plugin reads the link and its code out of the text itself.
        let target = (drive.account_id, drive.pending_cid);
        (link.link, clean(link.receive_code), target)
    } else {
        return Err(invalid(UNKNOWN_LINK.to_owned()));
    };
    let file_ids = if link.file_ids.is_empty() {
        share_root_ids(state, account_id, &url, receive_code.as_deref())
            .await
            .map_err(|err| ApiError::from_storage(&err, request_id))?
    } else {
        link.file_ids
    };
    if file_ids.is_empty() {
        return Err(invalid("分享里没有文件".to_owned()));
    }
    let req = ShareReceiveRequest {
        account_id,
        link: url,
        receive_code,
        file_ids,
        target_cid,
        organize_after: true,
        work,
    };
    start_share_receive(state, req, request_id).await?;
    Ok(SAVED)
}

/// Notes that a release picked from the channels by hand is being fetched for `id`.
pub(crate) async fn release_taken(state: &AppState, id: Uuid, activity: &str) {
    let result = async {
        let r = undone(state, id, "resource-search").await?;
        let sub = subscription_of(state, &r).await.map(|s| s.id);
        in_progress(state, &r, None, sub, Some(activity), "resource-search").await
    };
    if let Err(err) = result.await {
        tracing::warn!(request = %id, error = %err.detail, "request not marked as in progress");
    }
}

/// The administrator the bot acts as.
pub(crate) async fn acting_admin(state: &AppState) -> Result<Uuid, String> {
    UserRepo::list_public(state.db.pool())
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|u| u.role == UserRole::SuperAdmin && !u.disabled)
        .map(|u| u.id)
        .ok_or_else(|| "找不到可用的管理员账号".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn series(seasons: &[(i32, i32)]) -> ScrapedMediaDetails {
        let seasons: Vec<Value> = seasons
            .iter()
            .map(|(n, count)| json!({ "season_number": n, "episode_count": count }))
            .collect();
        serde_json::from_value(json!({
            "media_source": "tmdb", "media_external_id": "1", "tmdb_id": 1, "media_kind": "tv",
            "title": "t", "origin_countries": [], "genre_ids": [], "is_returning": false,
            "seasons": seasons, "cast": [], "metadata_json": null
        }))
        .unwrap()
    }

    fn ask(kind: &str, seasons: &[i32]) -> NewRequest {
        NewRequest {
            tmdb_id: 1,
            media_kind: kind.to_owned(),
            seasons: seasons.to_vec(),
            note: None,
        }
    }

    #[test]
    fn every_season_is_a_request_of_its_own() {
        let show = series(&[(0, 4), (1, 10), (2, 8), (3, 0)]);
        assert_eq!(seasons_of(&ask("movie", &[1]), &show), Ok(vec![None]));
        assert_eq!(
            seasons_of(&ask("tv", &[2, 1, 2]), &show),
            Ok(vec![Some(1), Some(2)])
        );
        assert_eq!(
            seasons_of(&ask("tv", &[]), &show),
            Ok(vec![Some(2)]),
            "an announced season without episodes is not the latest"
        );
        assert!(seasons_of(&ask("tv", &[4]), &show).is_err());
    }

    #[test]
    fn texts_are_trimmed_and_bounded() {
        assert_eq!(clean_text(Some("  要国语 ")).as_deref(), Some("要国语"));
        assert_eq!(clean_text(Some("   ")), None);
        let long = "字".repeat(MAX_TEXT_CHARS + 5);
        assert_eq!(
            clean_text(Some(&long)).unwrap().chars().count(),
            MAX_TEXT_CHARS
        );
        assert_eq!(label("沙丘", None), "《沙丘》");
        assert_eq!(label("沙丘：预言", Some(1)), "《沙丘：预言》第 1 季");
    }
}
