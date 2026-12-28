//! Media requests in the conversation: the list, one request with its buttons, and what the
//! buttons do.

use std::fmt::Write as _;
use std::sync::LazyLock;
use std::time::Duration;

use meridian_db::{MediaRequestRecord, RequestFilter, RequestRepo};
use meridian_plugin_host::MediaCard;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::flow::{Action, Buttons, Out, Reply, TitleHit, api_err, search_releases};
use crate::notifications::poster_url;
use crate::requests::{self, RequestLink, label};
use crate::state::ExpiringStore;
use crate::telegram::render::{esc, kind_icon, shorten};

const MAX_LISTED: i64 = 10;

/// What a button of a request does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestOp {
    Show,
    /// Subscribes to it and searches the channels.
    Approve,
    Reject,
    /// Lists the releases of the channels to choose from.
    Search,
    /// The next link sent in the conversation is for it.
    Link,
}

const OPS: [(RequestOp, &str); 5] = [
    (RequestOp::Show, "s"),
    (RequestOp::Approve, "a"),
    (RequestOp::Reject, "r"),
    (RequestOp::Search, "f"),
    (RequestOp::Link, "l"),
];

/// Telegram callback data of a request button. Unlike other buttons it needs nothing kept in
/// memory: requests are often answered long after the notification.
pub(crate) fn callback_data(id: Uuid, op: RequestOp) -> String {
    let code = OPS.iter().find(|(o, _)| *o == op).map_or("s", |(_, c)| c);
    format!("r:{code}:{}", id.simple())
}

pub(crate) fn parse_callback(data: &str) -> Option<Action> {
    let (code, id) = data.strip_prefix("r:")?.split_once(':')?;
    let (op, _) = OPS.iter().find(|(_, c)| *c == code)?;
    Some(Action::Request {
        id: Uuid::try_parse(id).ok()?,
        op: *op,
    })
}

/// The conversations whose next link is for a request.
static AWAITED: LazyLock<ExpiringStore<String, Uuid>> =
    LazyLock::new(|| ExpiringStore::new(Duration::from_mins(10), 200));

/// The request the link sent now is for.
pub(super) fn awaited(out: &Out) -> Option<Uuid> {
    AWAITED.get(&out.conversation())
}

pub(super) fn answered(out: &Out) {
    AWAITED.remove(&out.conversation());
}

fn state_line(r: &MediaRequestRecord) -> String {
    let with = |state: &str, detail: Option<&str>| match detail {
        Some(d) => format!("{state} · {}", shorten(d, 200)),
        None => state.to_owned(),
    };
    match r.status.as_str() {
        "pending" => "待处理".to_owned(),
        "approved" => with("获取中", r.activity.as_deref().or(r.search_note.as_deref())),
        "rejected" => with("已拒绝", r.reply.as_deref()),
        _ => "已入库".to_owned(),
    }
}

/// Buttons of a request in `status`.
pub(crate) fn buttons(id: Uuid, status: &str) -> Buttons {
    let button = |label: &str, op| (label.to_owned(), Action::Request { id, op });
    let approve = button("✅ 同意", RequestOp::Approve);
    let fetch = vec![
        button("🔎 选资源", RequestOp::Search),
        button("🔗 发链接", RequestOp::Link),
    ];
    match status {
        "pending" => vec![vec![approve, button("❌ 拒绝", RequestOp::Reject)], fetch],
        "approved" => vec![fetch],
        "rejected" => vec![vec![approve]],
        _ => Vec::new(),
    }
}

fn card(r: &MediaRequestRecord) -> Reply {
    let year = r
        .release_year
        .map(|y| format!(" ({y})"))
        .unwrap_or_default();
    let mut html = format!(
        "{} <b>{}</b>{year}\n🙋 {}",
        kind_icon(&r.media_kind),
        esc(&label(&r.title, r.season)),
        esc(&r.requester_username)
    );
    if let Some(note) = &r.note {
        let _ = write!(html, "\n💬 {}", esc(note));
    }
    let _ = write!(html, "\n📌 {}", esc(&state_line(r)));
    Reply {
        html,
        buttons: buttons(r.id, &r.status),
        card: Some(MediaCard {
            kind: r.media_kind.clone(),
            title: label(&r.title, r.season),
            year: r.release_year.and_then(|y| u16::try_from(y).ok()),
            tmdb_id: (r.media_source == "tmdb").then(|| r.media_external_id.clone()),
            ingest: Some(format!("{} · {}", r.requester_username, state_line(r))),
            overview: r.note.clone(),
            image_url: poster_url(r.poster_path.as_deref()),
            ..MediaCard::default()
        }),
        menu: false,
    }
}

/// Lists the undecided requests. Returns how many there are.
pub async fn list(out: &Out) -> Result<i64, String> {
    let pool = out.state().db.pool();
    let filter = RequestFilter {
        requester: None,
        status: Some("pending"),
    };
    let records = RequestRepo::list(pool, filter, 0, MAX_LISTED)
        .await
        .map_err(|e| e.to_string())?;
    let counts = RequestRepo::counts(pool, None)
        .await
        .map_err(|e| e.to_string())?;
    if records.is_empty() {
        out.say("没有待处理的求片").await?;
        return Ok(0);
    }
    let rows = records
        .iter()
        .map(|r| {
            let label = format!(
                "{} {} · {}",
                kind_icon(&r.media_kind),
                shorten(&label(&r.title, r.season), 40),
                shorten(&r.requester_username, 16)
            );
            let show = Action::Request {
                id: r.id,
                op: RequestOp::Show,
            };
            vec![(label, show)]
        })
        .collect();
    out.send(
        Reply::text(format!("🙋 <b>待处理的求片</b>（{}）", counts.pending)).with_buttons(rows),
    )
    .await?;
    Ok(counts.pending)
}

async fn load(out: &Out, id: Uuid) -> Result<MediaRequestRecord, String> {
    RequestRepo::find(out.state().db.pool(), id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "这条求片已经不在了".to_owned())
}

/// Runs a pressed button of a request.
pub(super) async fn on_request(out: &Out, id: Uuid, op: RequestOp) -> Result<(), String> {
    let state = out.state();
    let r = load(out, id).await?;
    let name = esc(&label(&r.title, r.season));
    let done = r.status == "fulfilled" || (op == RequestOp::Reject && r.status != "pending");
    match op {
        RequestOp::Show => {
            out.send(card(&r)).await?;
        }
        _ if done => {
            out.say(format!("{name}：{}", esc(&state_line(&r)))).await?;
        }
        RequestOp::Approve => {
            let admin = out.admin().await?;
            let r = requests::approve(state, admin, id, out.request_id())
                .await
                .map_err(|e| api_err(&e))?;
            out.watch().await;
            out.say(if r.status == "fulfilled" {
                format!("{name} 已经在媒体库里了")
            } else {
                format!("✅ 已同意 {name}，正在按渠道找资源，找到后自动入库")
            })
            .await?;
        }
        RequestOp::Reject => {
            let admin = out.admin().await?;
            requests::decide(state, admin, id, "rejected", None, out.request_id())
                .await
                .map_err(|e| api_err(&e))?;
            out.say(format!("已拒绝 {name}")).await?;
        }
        RequestOp::Search => {
            let hit = TitleHit {
                kind: r.media_kind.clone(),
                tmdb_id: r.media_external_id.parse().unwrap_or(0),
                title: r.title.clone(),
                original_title: r.original_title.clone(),
                year: r.release_year.and_then(|y| u16::try_from(y).ok()),
                overview: None,
                poster_path: r.poster_path.clone(),
                image_url: None,
                rating: None,
            };
            search_releases(out, &hit, None, Some(&r)).await?;
        }
        RequestOp::Link => {
            AWAITED.insert(out.conversation(), id);
            out.say(format!(
                "把 {name} 的网盘分享链接、磁力链或 ed2k 发过来，10 分钟内有效"
            ))
            .await?;
        }
    }
    Ok(())
}

/// Fetches request `id` from `link` and says how it went.
pub(super) async fn take_link(out: &Out, id: Uuid, link: RequestLink) -> Result<(), String> {
    let admin = out.admin().await?;
    let r = requests::ingest_link(out.state(), Some(admin), id, link, out.request_id())
        .await
        .map_err(|e| api_err(&e))?;
    out.watch().await;
    out.say(format!(
        "✅ {}：{}",
        esc(&label(&r.title, r.season)),
        esc(&state_line(&r))
    ))
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telegram_buttons_carry_the_request_themselves() {
        let id = Uuid::now_v7();
        for (op, _) in OPS {
            let data = callback_data(id, op);
            assert!(data.len() <= 64, "Telegram's limit");
            let parsed = parse_callback(&data);
            assert!(matches!(parsed, Some(Action::Request { id: i, op: o }) if i == id && o == op));
        }
        assert!(parse_callback("r:x:1").is_none());
        assert!(parse_callback("a:1:0").is_none());
    }

    #[test]
    fn decided_requests_offer_only_what_is_left() {
        let count = |status| buttons(Uuid::nil(), status).concat().len();
        assert_eq!(
            [
                count("pending"),
                count("approved"),
                count("rejected"),
                count("fulfilled")
            ],
            [4, 2, 1, 0]
        );
    }
}
