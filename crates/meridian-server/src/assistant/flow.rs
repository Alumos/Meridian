//! The conversation shared by the Telegram bot and the web assistant: searching titles and
//! releases, subscribing, and taking share links, magnets and ed2k links.
//!
//! Replies go out through [`Out`]; buttons carry an [`Action`] that the channel keeps (the
//! Telegram bot in a bounded memory store, the web assistant in the message row) and hands
//! back to [`on_action`] when it is pressed.

use std::fmt::Write as _;

use meridian_db::{AcquisitionRepo, DiscoverRepo, MediaRequestRecord, OrganizeRepo};
use meridian_plugin_host::MediaCard;
use meridian_storage::ShareListPage;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use super::picker::{self, Pick};
use super::request_cards::{self, RequestOp};
use super::web::WebOut;
use crate::acquisition::{magnet_hash, pending_target, workspace_account};
use crate::cloud_drive;
use crate::error::ApiError;
use crate::notifications::media_card;
use crate::requests::{self, RequestLink};
use crate::resource_search::{
    MediaQuery, MediaRef, ReleaseLink, download_link, search_media, search_sources,
};
use crate::routes::discover::{CreateSubscriptionRequest, subscribe_title};
use crate::routes::shares::{
    ShareIngestRequest, ShareReceiveRequest, share_root_ids, start_share_ingest,
    start_share_receive,
};
use crate::share_patrol::share_direct_settings;
use crate::state::AppState;
use crate::telegram::TgOut;
use crate::telegram::render::{
    MENU_HELP, MENU_RECENT, MENU_REQUESTS, MENU_SEARCH, MENU_TASKS, esc, human_size, kind_icon,
    shorten,
};

const MAX_TITLES: usize = 8;
const SHARE_PREVIEW_LINES: usize = 8;
const SHARE_PAGE_SIZE: u32 = 100;

/// A title found on `TMDb`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TitleHit {
    pub kind: String,
    pub tmdb_id: u64,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<u16>,
    pub overview: Option<String>,
    pub poster_path: Option<String>,
    pub image_url: Option<String>,
    pub rating: Option<f32>,
}

/// What a button does when pressed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Action {
    ShowTitle {
        hit: TitleHit,
    },
    SearchReleases {
        hit: TitleHit,
        /// One resource site (a search plugin instance); all of them when empty.
        #[serde(default)]
        source: Option<Uuid>,
    },
    Subscribe {
        hit: TitleHit,
    },
    /// A button of the release list `list`.
    Pick {
        list: Uuid,
        pick: Pick,
    },
    Receive {
        link: String,
        receive_code: Option<String>,
        /// The link belongs to a plugin's drive, not to 115.
        #[serde(default)]
        plugin_drive: bool,
        /// The media request it is for.
        #[serde(default)]
        request: Option<Uuid>,
    },
    Ingest {
        account_id: Uuid,
        link: String,
        receive_code: Option<String>,
        title: Option<String>,
        #[serde(default)]
        request: Option<Uuid>,
    },
    /// A button of a media request.
    Request {
        id: Uuid,
        #[serde(rename = "do")]
        op: RequestOp,
    },
}

impl Action {
    /// Pressing it once uses up every button of its message (a share is saved only once).
    #[must_use]
    pub const fn consumes(&self) -> bool {
        matches!(self, Self::Receive { .. } | Self::Ingest { .. })
    }

    /// Only changes the message it belongs to, at once.
    #[must_use]
    pub const fn is_instant(&self) -> bool {
        matches!(self, Self::Pick { pick, .. } if !matches!(pick, Pick::Take))
    }
}

/// Rows of `(label, action)`.
pub type Buttons = Vec<Vec<(String, Action)>>;

/// One message to send.
#[derive(Debug, Default)]
pub struct Reply {
    /// Telegram-style HTML, already escaped. The web also shows the tags of rich messages.
    pub html: String,
    pub buttons: Buttons,
    /// A title card shown with its artwork; `html` is then its caption.
    pub card: Option<MediaCard>,
    /// Shows the bot's persistent menu (Telegram only).
    pub menu: bool,
}

impl Reply {
    #[must_use]
    pub fn text(html: impl Into<String>) -> Self {
        Self {
            html: html.into(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_buttons(mut self, buttons: Buttons) -> Self {
        self.buttons = buttons;
        self
    }
}

/// A sent message that can be edited later.
#[derive(Debug, Clone, Copy)]
pub enum MsgRef {
    Telegram(i64),
    Web(Uuid),
}

/// Where replies go.
#[derive(Clone)]
pub enum Out {
    Telegram(TgOut),
    Web(WebOut),
}

impl Out {
    #[must_use]
    pub const fn state(&self) -> &AppState {
        match self {
            Self::Telegram(o) => &o.state,
            Self::Web(o) => &o.state,
        }
    }

    pub async fn send(&self, reply: Reply) -> Result<MsgRef, String> {
        match self {
            Self::Telegram(o) => o.send(reply).await,
            Self::Web(o) => o.send(reply).await,
        }
    }

    pub async fn edit(&self, msg: MsgRef, reply: Reply) -> Result<(), String> {
        match (self, msg) {
            (Self::Telegram(o), MsgRef::Telegram(id)) => o.edit(id, reply).await,
            (Self::Web(o), MsgRef::Web(id)) => o.edit(id, reply).await,
            _ => Ok(()),
        }
    }

    pub async fn say(&self, html: impl Into<String>) -> Result<MsgRef, String> {
        self.send(Reply::text(html)).await
    }

    /// Lets the web session receive the cards of newly indexed works for a while. The
    /// Telegram bot always receives them.
    pub(super) async fn watch(&self) {
        if let Self::Web(o) = self {
            o.watch().await;
        }
    }

    /// Names the conversation, for what is remembered until its next message.
    pub(super) fn conversation(&self) -> String {
        match self {
            Self::Telegram(o) => format!("telegram:{}", o.chat()),
            Self::Web(o) => format!("web:{}", o.session_id),
        }
    }

    /// Who decides on requests and subscribes.
    pub(super) async fn admin(&self) -> Result<Uuid, String> {
        match self {
            Self::Telegram(o) => requests::acting_admin(&o.state).await,
            Self::Web(o) => Ok(o.user_id),
        }
    }

    /// Request id recorded with the work started from this channel.
    pub(super) const fn request_id(&self) -> &'static str {
        match self {
            Self::Telegram(_) => "telegram",
            Self::Web(_) => "assistant",
        }
    }

    /// Source name shown on downloads started from this channel.
    const fn source(&self) -> &'static str {
        match self {
            Self::Telegram(_) => "Telegram",
            Self::Web(_) => "Meridian 助手",
        }
    }

    const fn help(&self) -> &'static str {
        match self {
            Self::Telegram(_) => {
                "<b>Meridian 机器人</b>\n\n\
                 🔍 发送片名：搜索影片，查看详情、搜资源或订阅\n\
                 📦 发送网盘分享链接：看过内容后选择怎么入库\n\
                 🧲 发送磁力链或 ed2k：交给 115 离线下载，完成后自动整理入库\n\
                 🙋 求片：同意、拒绝，或者选资源、发链接入库\n\
                 🆕 新片入库时会推送海报卡片"
            }
            Self::Web(_) => {
                "<b>Meridian 助手</b>\n\n\
                 🔍 <code>/search 片名</code>：搜索影片，查看详情、搜资源或订阅\n\
                 📦 粘贴网盘分享链接：看过内容后选择怎么入库\n\
                 🧲 粘贴磁力链或 ed2k：交给 115 离线下载，完成后自动整理入库\n\
                 🙋 <code>/requests</code> 处理求片 · 🆕 <code>/recent</code> 最近入库 · 📥 <code>/tasks</code> 下载任务\n\
                 💬 其他问题交给已配置的大模型，它可以读取近期日志帮你排查，但不能修改任何设置"
            }
        }
    }
}

/// Handles commands, menu labels and links. Returns `false` for free text, which each channel
/// treats its own way.
pub async fn on_command_or_link(out: &Out, text: &str) -> Result<bool, String> {
    let (cmd, arg) = match text.strip_prefix('/') {
        Some(rest) => {
            let (c, a) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            (
                c.split('@').next().unwrap_or(c).to_ascii_lowercase(),
                a.trim(),
            )
        }
        None => (String::new(), ""),
    };
    match (cmd.as_str(), text) {
        ("start" | "help" | "menu", _) | (_, MENU_HELP) => {
            out.send(Reply {
                html: out.help().to_owned(),
                menu: true,
                ..Reply::default()
            })
            .await?;
            return Ok(true);
        }
        ("search", _) if !arg.is_empty() => {
            search_titles(out, arg).await?;
            return Ok(true);
        }
        ("search", _) | (_, MENU_SEARCH) => {
            out.say("发送片名即可搜索，例如：<code>/search 沙丘</code>")
                .await?;
            return Ok(true);
        }
        ("recent", _) | (_, MENU_RECENT) => {
            recent(out).await?;
            return Ok(true);
        }
        ("requests", _) | (_, MENU_REQUESTS) => {
            request_cards::list(out).await?;
            return Ok(true);
        }
        ("tasks", _) | (_, MENU_TASKS) => {
            tasks(out).await?;
            return Ok(true);
        }
        (c, _) if !c.is_empty() => {
            out.send(Reply {
                html: out.help().to_owned(),
                menu: true,
                ..Reply::default()
            })
            .await?;
            return Ok(true);
        }
        _ => {}
    }

    let request = request_cards::awaited(out);
    let links = download_links(text);
    if !links.is_empty() {
        match request {
            Some(id) => {
                let link = RequestLink {
                    link: text.to_owned(),
                    ..RequestLink::default()
                };
                request_cards::take_link(out, id, link).await?;
            }
            None => offline(out, &links).await?,
        }
    } else if let Some(share) = share_link(text) {
        let account = workspace_account(out.state()).await?;
        let link = format!("https://115cdn.com/s/{}", share.share_code);
        share_preview(out, account, link, share.receive_code, request).await?;
    } else if let Some(drive) = cloud_drive::share_drive(out.state(), text).await? {
        // The plugin reads the link and its code out of the message itself.
        drive_share_preview(out, drive.account_id, text.to_owned(), request).await?;
    } else {
        return Ok(false);
    }
    // One that could not be read leaves the request waiting for another link.
    request_cards::answered(out);
    Ok(true)
}

/// Runs a pressed button.
pub async fn on_action(out: &Out, action: Action) -> Result<(), String> {
    match action {
        Action::ShowTitle { hit } => show_title(out, hit).await,
        Action::SearchReleases { hit, source } => search_releases(out, &hit, source, None).await,
        Action::Subscribe { hit } => subscribe(out, &hit).await,
        Action::Pick { list, pick } => picker::on_pick(out, list, pick).await,
        Action::Request { id, op } => request_cards::on_request(out, id, op).await,
        Action::Receive {
            link,
            receive_code,
            request: Some(id),
            ..
        } => {
            let link = RequestLink {
                link,
                receive_code,
                ..RequestLink::default()
            };
            request_cards::take_link(out, id, link).await
        }
        Action::Ingest {
            link,
            receive_code,
            title,
            request: Some(id),
            ..
        } => {
            let link = RequestLink {
                link,
                receive_code,
                direct: true,
                dir_name: title,
                ..RequestLink::default()
            };
            request_cards::take_link(out, id, link).await
        }
        Action::Receive {
            link,
            receive_code,
            plugin_drive,
            request: None,
        } => {
            let target = if plugin_drive {
                let drive = cloud_drive::share_drive(out.state(), &link)
                    .await?
                    .ok_or("这个网盘的插件已卸载")?;
                (drive.account_id, drive.pending_cid)
            } else {
                pending_target(out.state()).await?
            };
            receive(out, target, link, receive_code).await
        }
        Action::Ingest {
            account_id,
            link,
            receive_code,
            title,
            request: None,
        } => ingest(out, account_id, link, receive_code, title).await,
    }
}

pub(super) fn api_err(err: &ApiError) -> String {
    err.detail.clone()
}

/// Magnet and ed2k links in a message, wherever they start: people paste them right behind
/// other text or behind each other.
pub(crate) fn download_links(text: &str) -> Vec<String> {
    let lower = text.to_ascii_lowercase();
    let mut starts: Vec<usize> = ["magnet:?", "ed2k://"]
        .iter()
        .flat_map(|scheme| lower.match_indices(scheme).map(|(at, _)| at))
        .collect();
    starts.sort_unstable();
    starts
        .iter()
        .enumerate()
        .map(|(n, &start)| {
            let end = starts.get(n + 1).copied().unwrap_or(text.len());
            let rest = &text[start..end];
            ed2k_file_link(rest)
                .unwrap_or_else(|| {
                    rest.split(char::is_whitespace)
                        .next()
                        .unwrap_or_default()
                        .trim_end_matches(['，', '。', '；', '、', '）', '】', '」'])
                })
                .to_owned()
        })
        .collect()
}

/// The `ed2k://|file|name|size|hash|…/` link `text` starts with. The name may contain spaces, so
/// the link ends where its fields do.
fn ed2k_file_link(text: &str) -> Option<&str> {
    let line = text.lines().next()?;
    let fields: Vec<&str> = line.splitn(6, '|').collect();
    let [_, kind, _, size, hash, tail] = fields[..] else {
        return None;
    };
    if !kind.eq_ignore_ascii_case("file")
        || size.parse::<u64>().is_err()
        || hash.len() != 32
        || !hash.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    // Optional fields such as `h=…|` may stand between the hash and the closing slash.
    let extra = tail.split(char::is_whitespace).next().unwrap_or_default();
    let extra_len = if extra.starts_with('/') {
        1
    } else if let Some(at) = extra.find("|/") {
        at + 2
    } else {
        extra.rfind('|').map_or(0, |at| at + 1)
    };
    Some(&line[..line.len() - tail.len() + extra_len])
}

/// A 115 share link (with its access code) in a message.
pub(crate) fn share_link(text: &str) -> Option<p115_client::ShareLink> {
    let lower = text.to_ascii_lowercase();
    if !lower.contains("/s/") {
        return None;
    }
    p115_client::parse_share_link(text)
}

use crate::routes::emby::compat::percent_decode_query_val as percent_decode;

/// Display name of a magnet (`dn`) or ed2k link.
pub(crate) fn link_name(link: &str) -> String {
    if let Some(query) = link.strip_prefix("magnet:?") {
        if let Some(dn) = query
            .split('&')
            .find_map(|kv| kv.strip_prefix("dn="))
            .map(percent_decode)
            .filter(|s| !s.trim().is_empty())
        {
            return dn;
        }
        return magnet_hash(link).map_or_else(
            || "磁力任务".to_owned(),
            |h| format!("磁力 {}", &h[..h.len().min(8)]),
        );
    }
    link.split('|')
        .nth(2)
        .map(percent_decode)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "ed2k 任务".to_owned())
}

pub(crate) fn ed2k_size(link: &str) -> Option<u64> {
    link.split('|').nth(3)?.parse().ok()
}

/// Searches `TMDb` and lists the titles as buttons. Returns what was found.
pub async fn search_titles(out: &Out, query: &str) -> Result<Vec<TitleHit>, String> {
    let query = shorten(query, 60);
    let client = out
        .state()
        .media_pipeline
        .build_tmdb_client()
        .await
        .map_err(|_| "尚未配置 TMDb 密钥，请先在「系统与凭据库」里填写".to_owned())?;
    let items = client
        .search_multi(&query, 1)
        .await
        .map_err(|e| e.to_string())?;
    let hits: Vec<TitleHit> = items
        .into_iter()
        .filter(|i| matches!(i.media_kind.as_str(), "movie" | "tv" | "anime"))
        .take(MAX_TITLES)
        .map(|i| TitleHit {
            kind: i.media_kind,
            tmdb_id: i.tmdb_id,
            title: i.title,
            original_title: i.original_title,
            year: i.release_year,
            overview: i.overview,
            poster_path: i.poster_path,
            image_url: i.backdrop_url.or(i.poster_url),
            rating: i.rating_tmdb,
        })
        .collect();
    if hits.is_empty() {
        out.say(format!("没有找到「{}」", esc(&query))).await?;
        return Ok(hits);
    }
    let buttons = hits
        .iter()
        .map(|h| {
            let year = h.year.map(|y| format!(" ({y})")).unwrap_or_default();
            vec![(
                format!("{} {}{year}", kind_icon(&h.kind), h.title),
                Action::ShowTitle { hit: h.clone() },
            )]
        })
        .collect();
    out.send(Reply::text(format!("🔍 「{}」的搜索结果", esc(&query))).with_buttons(buttons))
        .await?;
    Ok(hits)
}

async fn show_title(out: &Out, hit: TitleHit) -> Result<(), String> {
    let ext = hit.tmdb_id.to_string();
    let in_library = DiscoverRepo::find_indexed_external_ids(
        out.state().db.pool(),
        "tmdb",
        std::slice::from_ref(&ext),
    )
    .await
    .is_ok_and(|m| m.keys().any(|(id, _)| *id == ext));
    let card = MediaCard {
        kind: hit.kind.clone(),
        title: hit.title.clone(),
        original_title: hit
            .original_title
            .clone()
            .filter(|o| o.trim() != hit.title.trim()),
        year: hit.year,
        tmdb_id: Some(ext),
        rating: hit.rating.filter(|r| *r > 0.0),
        ingest: in_library.then(|| "✅ 已在库中".to_owned()),
        overview: hit.overview.clone(),
        image_url: hit.image_url.clone(),
        ..MediaCard::default()
    };
    let sources = search_sources(out.state()).await.unwrap_or_default();
    let search = |label: String, source| {
        let hit = hit.clone();
        (label, Action::SearchReleases { hit, source })
    };
    let all = if sources.len() > 1 {
        "🔎 聚合搜索"
    } else {
        "🔎 搜资源"
    };
    let mut buttons = vec![vec![
        search(all.to_owned(), None),
        ("➕ 订阅".to_owned(), Action::Subscribe { hit: hit.clone() }),
    ]];
    if sources.len() > 1 {
        let single: Vec<_> = sources
            .into_iter()
            .map(|s| search(format!("📡 {}", shorten(&s.display_name, 20)), Some(s.id)))
            .collect();
        buttons.extend(single.chunks(2).map(<[_]>::to_vec));
    }
    out.send(Reply {
        html: crate::telegram::render::card_caption(&card, &[]),
        buttons,
        card: Some(card),
        menu: false,
    })
    .await?;
    Ok(())
}

fn hit_heading(hit: &TitleHit) -> String {
    match hit.year {
        Some(y) => format!("《{}》({y})", hit.title),
        None => format!("《{}》", hit.title),
    }
}

/// Searches one resource site, or all of them; every site's releases come as a list of their
/// own. What is taken from them counts for `request`.
pub(super) async fn search_releases(
    out: &Out,
    hit: &TitleHit,
    source: Option<Uuid>,
    request: Option<&MediaRequestRecord>,
) -> Result<(), String> {
    let heading = esc(&match request {
        Some(r) => requests::label(&r.title, r.season),
        None => hit_heading(hit),
    });
    let msg = out.say(format!("🔎 正在搜索 {heading} 的资源…")).await?;
    let q = MediaQuery {
        kind: hit.kind.clone(),
        tmdb_id: i64::try_from(hit.tmdb_id).ok(),
        title: hit.title.clone(),
        original_title: hit.original_title.clone(),
        year: hit.year,
        season: request
            .and_then(|r| r.season)
            .and_then(|s| u32::try_from(s).ok()),
    };
    let media = q.tmdb_id.map(|tmdb_id| MediaRef {
        kind: q.kind.clone(),
        tmdb_id,
        request: request.map(|r| r.id),
    });
    let mut results = match search_media(out.state(), &q, source).await {
        Ok(r) => r,
        Err(err) => {
            let _ = out
                .edit(msg, Reply::text(format!("⚠️ {}", esc(&err))))
                .await;
            return Ok(());
        }
    };
    if source.is_some() && results.first().is_some_and(|s| !s.releases.is_empty()) {
        return picker::show(out, &heading, media, results.swap_remove(0), Some(msg)).await;
    }
    let mut text = format!("<b>{heading} 的资源</b>\n");
    for src in &results {
        let name = esc(&src.name);
        let _ = match &src.error {
            Some(err) => write!(text, "\n⚠️ {name}：{}", esc(&shorten(err, 60))),
            None if src.releases.is_empty() => write!(text, "\n{name}：没有找到资源"),
            None => write!(text, "\n{name}：{} 条", src.releases.len()),
        };
    }
    out.edit(msg, Reply::text(text)).await?;
    for src in results {
        if !src.releases.is_empty() {
            picker::show(out, &heading, media.clone(), src, None).await?;
        }
    }
    Ok(())
}

async fn subscribe(out: &Out, hit: &TitleHit) -> Result<(), String> {
    let admin = out.admin().await?;
    let payload = CreateSubscriptionRequest {
        tmdb_id: hit.tmdb_id,
        media_kind: hit.kind.clone(),
        title: hit.title.clone(),
        original_title: hit.original_title.clone(),
        release_year: hit.year.and_then(|y| i16::try_from(y).ok()),
        poster_path: hit.poster_path.clone(),
        overview: hit.overview.clone(),
        target_season: None,
    };
    let (sub, created) = subscribe_title(out.state(), admin, payload, out.request_id())
        .await
        .map_err(|e| api_err(&e))?;
    let heading = esc(&hit_heading(hit));
    if sub.state == "fulfilled" {
        out.say(format!("{heading} 已经在媒体库里了")).await?;
    } else if created {
        out.say(format!("✅ 已订阅 {heading}，正在找资源，找到后自动入库"))
            .await?;
    } else {
        out.say(format!("{heading} 已经在订阅中")).await?;
    }
    Ok(())
}

/// Shows what a 115 share holds, with the ways of taking it.
pub(super) async fn share_preview(
    out: &Out,
    account_id: Uuid,
    link: String,
    receive_code: Option<String>,
    request: Option<Uuid>,
) -> Result<(), String> {
    let (text, page) = describe_share(out, account_id, &link, receive_code.as_deref()).await?;
    let direct = share_direct_settings(out.state())
        .await
        .is_ok_and(|s| s.enabled);
    let mut row = vec![(
        "📥 转存入库".to_owned(),
        Action::Receive {
            link: link.clone(),
            receive_code: page.receive_code.clone(),
            plugin_drive: false,
            request,
        },
    )];
    if direct {
        row.push((
            "🔗 分享入库".to_owned(),
            Action::Ingest {
                account_id,
                link,
                title: Some(share_title(&page)),
                receive_code: page.receive_code,
                request,
            },
        ));
    }
    out.send(Reply::text(text).with_buttons(vec![row])).await?;
    Ok(())
}

/// Shows what a share of a plugin's drive holds; it can only be saved into the drive.
async fn drive_share_preview(
    out: &Out,
    account_id: Uuid,
    link: String,
    request: Option<Uuid>,
) -> Result<(), String> {
    let (text, _) = describe_share(out, account_id, &link, None).await?;
    let save = Action::Receive {
        link,
        receive_code: None,
        plugin_drive: true,
        request,
    };
    let row = vec![("📥 转存入库".to_owned(), save)];
    out.send(Reply::text(text).with_buttons(vec![row])).await?;
    Ok(())
}

fn share_title(page: &ShareListPage) -> String {
    page.title
        .clone()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| page.share_code.clone())
}

/// Reads the first page of a share and lists its first files.
async fn describe_share(
    out: &Out,
    account_id: Uuid,
    link: &str,
    receive_code: Option<&str>,
) -> Result<(String, ShareListPage), String> {
    let page = out
        .state()
        .p115_fs()
        .share_list(account_id, link, receive_code, None, 1, SHARE_PAGE_SIZE)
        .await
        .map_err(|e| e.to_string())?;
    let mut text = format!(
        "📦 <b>{}</b>\n共 {} 项\n",
        esc(&share_title(&page)),
        page.total
    );
    for e in page.entries.iter().take(SHARE_PREVIEW_LINES) {
        if e.is_dir {
            let _ = write!(text, "\n📁 {}", esc(&shorten(&e.name, 60)));
        } else {
            let _ = write!(
                text,
                "\n🎞 {} · {}",
                esc(&shorten(&e.name, 60)),
                human_size(e.size_bytes)
            );
        }
    }
    if page.entries.len() > SHARE_PREVIEW_LINES || page.total > page.entries.len() as u64 {
        text.push_str("\n…");
    }
    Ok((text, page))
}

async fn receive(
    out: &Out,
    (account_id, pending_cid): (Uuid, String),
    link: String,
    receive_code: Option<String>,
) -> Result<(), String> {
    let file_ids = share_root_ids(out.state(), account_id, &link, receive_code.as_deref())
        .await
        .map_err(|e| e.to_string())?;
    if file_ids.is_empty() {
        return Err("分享里没有文件".to_owned());
    }
    let req = ShareReceiveRequest {
        account_id,
        link,
        receive_code,
        file_ids,
        target_cid: pending_cid,
        organize_after: true,
        work: None,
    };
    let (received, _) = start_share_receive(out.state(), req, out.request_id())
        .await
        .map_err(|e| api_err(&e))?;
    out.watch().await;
    out.say(format!(
        "✅ 已转存 {received} 项到待整理目录，正在整理入库，完成后会推送通知"
    ))
    .await?;
    Ok(())
}

async fn ingest(
    out: &Out,
    account_id: Uuid,
    link: String,
    receive_code: Option<String>,
    title: Option<String>,
) -> Result<(), String> {
    let req = ShareIngestRequest {
        account_id,
        link,
        receive_code,
        cid: None,
        dir_name: title,
        file_ids: Vec::new(),
        work: None,
    };
    let outcome = start_share_ingest(out.state(), req, out.request_id())
        .await
        .map_err(|e| api_err(&e))?;
    out.watch().await;
    out.say(if outcome.saved {
        "✅ 分享不是长期有效，已改为转存到待整理目录，正在整理入库，完成后会推送通知"
    } else {
        "✅ 已开始分享入库，不占网盘空间，完成后会推送通知"
    })
    .await?;
    Ok(())
}

async fn offline(out: &Out, links: &[String]) -> Result<(), String> {
    let mut ok = Vec::new();
    let mut failed = Vec::new();
    for link in links.iter().take(10) {
        let name = link_name(link);
        let hash = magnet_hash(link);
        let release = ReleaseLink {
            link,
            shown_link: None,
            title: &name,
            size_bytes: ed2k_size(link),
            info_hash: hash.as_deref(),
            source: Some(out.source()),
            subscription_id: None,
            season: None,
            episodes: &[],
            work: None,
        };
        match download_link(out.state(), &release, true).await {
            Ok(downloader) => ok.push((name, downloader)),
            Err(err) => failed.push((name, err)),
        }
    }
    if !ok.is_empty() {
        out.watch().await;
    }
    let mut text = String::new();
    if let Some((_, downloader)) = ok.first() {
        let _ = write!(text, "✅ 已提交 {} 个任务到{}", ok.len(), esc(downloader));
        for (name, _) in &ok {
            let _ = write!(text, "\n<code>{}</code>", esc(&shorten(name, 80)));
        }
        text.push_str("\n下载完成后自动整理入库");
    }
    for (name, err) in &failed {
        if !text.is_empty() {
            text.push('\n');
        }
        let _ = write!(text, "⚠️ {}：{}", esc(&shorten(name, 60)), esc(err));
    }
    out.say(text).await?;
    Ok(())
}

/// Lists titles indexed in the last 30 days. Returns how many were shown.
pub async fn recent(out: &Out) -> Result<usize, String> {
    let since = OffsetDateTime::now_utc() - time::Duration::days(30);
    let rows = OrganizeRepo::indexed_cards_since(out.state().db.pool(), since, 10)
        .await
        .map_err(|e| e.to_string())?;
    if rows.is_empty() {
        out.say("最近 30 天没有新入库").await?;
        return Ok(0);
    }
    let mut text = "<b>🆕 最近入库</b>\n".to_owned();
    for row in &rows {
        let card = media_card(row);
        let year = card.year.map(|y| format!(" ({y})")).unwrap_or_default();
        let _ = write!(
            text,
            "\n{} <b>{}</b>{year}",
            kind_icon(&card.kind),
            esc(&card.title)
        );
        let mut facts: Vec<String> = card.quality.iter().take(3).cloned().collect();
        if let Some(e) = &card.episodes {
            facts.insert(0, e.clone());
        }
        if let Some(i) = &card.ingest {
            facts.push(i.clone());
        }
        if !facts.is_empty() {
            let _ = write!(text, "\n<code>{}</code>", esc(&facts.join(" · ")));
        }
    }
    out.say(text).await?;
    Ok(rows.len())
}

/// Lists running downloads. Returns how many are running.
pub async fn tasks(out: &Out) -> Result<usize, String> {
    let active = AcquisitionRepo::list_active(out.state().db.pool())
        .await
        .map_err(|e| e.to_string())?;
    if active.is_empty() {
        out.say("当前没有下载任务").await?;
        return Ok(0);
    }
    let mut text = format!("<b>📥 下载任务</b>（{}）\n", active.len());
    for a in active.iter().take(10) {
        let label = a.subscription_title.as_deref().unwrap_or(&a.release_name);
        let _ = write!(
            text,
            "\n<b>{}</b> · {:.0}%\n<code>{}</code>",
            esc(&shorten(label, 40)),
            a.progress * 100.0,
            esc(&shorten(&a.release_name, 70))
        );
    }
    out.say(text).await?;
    Ok(active.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_recognized() {
        let text = "看这个 magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Dune.2021.2160p 和 ed2k://|file|a%20b.mkv|1024|ABC|/";
        let links = download_links(text);
        assert_eq!(links.len(), 2);
        assert_eq!(link_name(&links[0]), "Dune.2021.2160p");
        assert_eq!(link_name(&links[1]), "a b.mkv");
        assert_eq!(ed2k_size(&links[1]), Some(1024));
        assert!(share_link("沙丘").is_none());
        assert!(share_link("dunepart2").is_none());
        let s = share_link("链接：https://115cdn.com/s/swabc123 访问码：x1y2").unwrap();
        assert_eq!(s.share_code, "swabc123");
        assert_eq!(s.receive_code.as_deref(), Some("x1y2"));
        let s = share_link("https://115cdn.com/s/swhabc12xy?password=ADSB").unwrap();
        assert_eq!(s.receive_code.as_deref(), Some("ADSB"));
    }

    #[test]
    fn download_links_are_found_inside_text() {
        const HASH: &str = "0123456789ABCDEF0123456789ABCDEF";
        let spaced = format!("ed2k://|file|My Movie 2024.mkv|1024|{HASH}|/");
        let hashed = format!("ed2k://|file|沙丘 第二部.mkv|2048|{HASH}|h=ABCDEFGH|/");
        let open = format!("ED2K://|file|a.mkv|1|{HASH}|");
        let magnet = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567";

        assert_eq!(download_links(&spaced), [spaced.as_str()]);
        assert_eq!(link_name(&spaced), "My Movie 2024.mkv");
        assert_eq!(ed2k_size(&spaced), Some(1024));
        assert_eq!(
            download_links(&format!("链接：{spaced}，谢谢 a|/")),
            [spaced.as_str()]
        );
        assert_eq!(
            download_links(&format!("{spaced}{hashed}\n{open} 看看")),
            [spaced.as_str(), hashed.as_str(), open.as_str()]
        );
        assert_eq!(
            download_links(&format!("磁力：{magnet}。\n{hashed}")),
            [magnet, hashed.as_str()]
        );
        // Fields escaped by a browser are passed on as they are.
        let escaped = format!("ed2k://%7Cfile%7Ca.mkv%7C1%7C{HASH}%7C/");
        assert_eq!(download_links(&escaped), [escaped.as_str()]);
        assert!(download_links("ed2k 和 magnet 是什么").is_empty());
    }

    #[test]
    fn actions_round_trip_as_json() {
        let a = Action::Receive {
            link: "https://115cdn.com/s/swabc123".to_owned(),
            receive_code: Some("ADSB".to_owned()),
            plugin_drive: true,
            request: None,
        };
        let mut v = serde_json::to_value(&a).unwrap();
        assert_eq!(v["op"], "receive");
        // Buttons stored before other drives were supported are 115 ones.
        v.as_object_mut().unwrap().remove("plugin_drive");
        let back: Action = serde_json::from_value(v).unwrap();
        assert!(back.consumes());
        assert!(matches!(
            back,
            Action::Receive {
                plugin_drive: false,
                ..
            }
        ));
    }
}
