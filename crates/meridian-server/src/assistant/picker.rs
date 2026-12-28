//! The release list of one resource site: numbered buttons tick releases across pages, then
//! one button takes everything ticked.
//!
//! Lists live in memory for [`TTL`]; buttons carry only the list's id.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex;
use uuid::Uuid;

use super::flow::{Action, Buttons, MsgRef, Out, Reply, share_preview};
use crate::resource_search::{MediaRef, SourceResults, TakeOutcome, TakeRequest, take_release};
use crate::state::ExpiringStore;
use crate::telegram::render::{esc, human_size, shorten};

const TTL: Duration = Duration::from_hours(2);
const MAX_LISTS: usize = 200;
const MAX_RELEASES: usize = 200;
const PAGE_SIZE: usize = 10;
const BUTTONS_PER_ROW: usize = 5;

/// What a button of a release list does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Pick {
    Toggle {
        index: usize,
    },
    Page {
        page: usize,
    },
    /// Ticks the whole page, or clears it when it is all ticked.
    TogglePage,
    Take,
}

struct Picker {
    heading: String,
    media: Option<MediaRef>,
    results: SourceResults,
    ticked: BTreeSet<usize>,
    taken: BTreeSet<usize>,
    page: usize,
    msg: Option<MsgRef>,
}

type Shared = Arc<Mutex<Picker>>;

static LISTS: LazyLock<ExpiringStore<Uuid, Shared>> =
    LazyLock::new(|| ExpiringStore::new(TTL, MAX_LISTS));

fn keep(picker: Picker) -> (Uuid, Shared) {
    let id = Uuid::now_v7();
    let shared = Arc::new(Mutex::new(picker));
    LISTS.insert(id, shared.clone());
    (id, shared)
}

fn find(id: Uuid) -> Option<Shared> {
    LISTS.touch(&id)
}

impl Picker {
    fn new(heading: String, media: Option<MediaRef>, mut results: SourceResults) -> Self {
        results.releases.truncate(MAX_RELEASES);
        Self {
            heading,
            media,
            results,
            ticked: BTreeSet::new(),
            taken: BTreeSet::new(),
            page: 0,
            msg: None,
        }
    }

    fn pages(&self) -> usize {
        self.results.releases.len().div_ceil(PAGE_SIZE).max(1)
    }

    fn page_range(&self) -> std::ops::Range<usize> {
        let start = self.page * PAGE_SIZE;
        start..(start + PAGE_SIZE).min(self.results.releases.len())
    }

    /// Points needed to unlock a release that is not unlocked yet.
    fn points(&self, index: usize) -> Option<u64> {
        let extra = &self.results.releases.get(index)?.candidate.extra;
        if extra.get("unlocked").and_then(Value::as_bool) == Some(true) {
            return None;
        }
        extra.get("unlock_points").and_then(Value::as_u64)
    }

    /// Applies a press that only changes what the list shows.
    fn apply(&mut self, pick: Pick) {
        match pick {
            Pick::Toggle { index } if index < self.results.releases.len() => {
                if !self.ticked.remove(&index) {
                    self.ticked.insert(index);
                }
            }
            Pick::Page { page } => self.page = page.min(self.pages() - 1),
            Pick::TogglePage => {
                let page = self.page_range();
                if page.clone().all(|i| self.ticked.contains(&i)) {
                    self.ticked.retain(|i| !page.contains(i));
                } else {
                    self.ticked.extend(page);
                }
            }
            Pick::Toggle { .. } | Pick::Take => {}
        }
    }

    fn render(&self, id: Uuid) -> Reply {
        let mut text = format!(
            "📡 <b>{}</b> · {} 条\n{}\n",
            esc(&self.results.name),
            self.results.releases.len(),
            self.heading
        );
        for i in self.page_range() {
            let c = &self.results.releases[i].candidate;
            let mut facts = Vec::new();
            if let Some(s) = c.size_bytes.filter(|s| *s > 0) {
                facts.push(human_size(s));
            }
            if let Some(res) = &c.resolution {
                facts.push(res.clone());
            }
            facts.push(
                if c.extra.get("delivery").and_then(Value::as_str) == Some("p115_rapid") {
                    "115 秒传".to_owned()
                } else if c.share_code.is_some()
                    || c.extra.get("pan").and_then(Value::as_str) == Some("115")
                {
                    "115 分享".to_owned()
                } else {
                    "磁力".to_owned()
                },
            );
            if let Some(p) = self.points(i) {
                facts.push(format!("{p} {}", self.results.unit));
            }
            if self.taken.contains(&i) {
                facts.push("已获取".to_owned());
            }
            let mark = if self.ticked.contains(&i) { "✅ " } else { "" };
            let _ = write!(
                text,
                "\n{mark}<b>{}.</b> {}\n<code>{}</code>\n",
                i + 1,
                esc(&facts.join(" · ")),
                esc(&shorten(&c.title, 90))
            );
        }
        Reply::text(text).with_buttons(self.buttons(id))
    }

    fn buttons(&self, id: Uuid) -> Buttons {
        let pick = |pick| Action::Pick { list: id, pick };
        let page = self.page_range();
        let numbers: Vec<(String, Action)> = page
            .clone()
            .map(|index| {
                let label = if self.ticked.contains(&index) {
                    format!("✅ {}", index + 1)
                } else {
                    (index + 1).to_string()
                };
                (label, pick(Pick::Toggle { index }))
            })
            .collect();
        let mut rows: Buttons = numbers.chunks(BUTTONS_PER_ROW).map(<[_]>::to_vec).collect();
        let mut nav = Vec::new();
        if self.page > 0 {
            let to = Pick::Page {
                page: self.page - 1,
            };
            nav.push(("‹ 上一页".to_owned(), pick(to)));
        }
        if page.len() > 1 {
            let all = page.clone().all(|i| self.ticked.contains(&i));
            let label = if all { "取消全选" } else { "全选本页" };
            nav.push((label.to_owned(), pick(Pick::TogglePage)));
        }
        if self.page + 1 < self.pages() {
            let to = Pick::Page {
                page: self.page + 1,
            };
            nav.push((
                format!("下一页 {}/{} ›", self.page + 1, self.pages()),
                pick(to),
            ));
        }
        if !nav.is_empty() {
            rows.push(nav);
        }
        if !self.ticked.is_empty() {
            let points: u64 = self.ticked.iter().filter_map(|i| self.points(*i)).sum();
            let mut label = format!("📥 获取所选 {} 项", self.ticked.len());
            if points > 0 {
                let _ = write!(label, " · {points} {}", self.results.unit);
            }
            rows.push(vec![(label, pick(Pick::Take))]);
        }
        rows
    }
}

/// Posts what one resource site found as a list of its own; `msg` is reused when given.
pub async fn show(
    out: &Out,
    heading: &str,
    media: Option<MediaRef>,
    results: SourceResults,
    msg: Option<MsgRef>,
) -> Result<(), String> {
    let (id, shared) = keep(Picker::new(heading.to_owned(), media, results));
    let mut list = shared.lock().await;
    let reply = list.render(id);
    list.msg = Some(match msg {
        Some(msg) => {
            out.edit(msg, reply).await?;
            msg
        }
        None => out.send(reply).await?,
    });
    Ok(())
}

/// Runs a pressed button of a list.
pub async fn on_pick(out: &Out, id: Uuid, pick: Pick) -> Result<(), String> {
    let shared = find(id).ok_or_else(|| "这份资源列表已过期，请重新搜索".to_owned())?;
    // Held while releases are taken, so a second press cannot take them twice.
    let mut list = shared.lock().await;
    if pick == Pick::Take {
        take_ticked(out, &mut list).await?;
    } else {
        list.apply(pick);
    }
    match list.msg {
        Some(msg) => out.edit(msg, list.render(id)).await,
        None => Ok(()),
    }
}

/// Takes every ticked release: magnets go to the downloader, 115 shares each come back as a
/// preview to receive or ingest. Those that failed stay ticked.
async fn take_ticked(out: &Out, list: &mut Picker) -> Result<(), String> {
    let mut downloads: Vec<(String, String)> = Vec::new();
    let mut rapids: Vec<(String, usize)> = Vec::new();
    let mut failed: Vec<(String, String)> = Vec::new();
    for index in list.ticked.clone() {
        let candidate = list.results.releases[index].candidate.clone();
        let title = shorten(&candidate.title, 80);
        let req = TakeRequest {
            instance_id: list.results.instance_id,
            candidate,
            season: None,
            media: list.media.clone(),
            selected_files: Vec::new(),
        };
        let outcome = match take_release(out.state(), &req).await {
            Ok(TakeOutcome::Share {
                account_id,
                link,
                receive_code,
            }) => {
                let request = list.media.as_ref().and_then(|m| m.request);
                share_preview(out, account_id, link, receive_code, request).await
            }
            Ok(TakeOutcome::Download { downloader }) => {
                downloads.push((title.clone(), downloader));
                Ok(())
            }
            Ok(TakeOutcome::Rapid { file_count, .. }) => {
                rapids.push((title.clone(), file_count));
                Ok(())
            }
            Err(err) => Err(err),
        };
        match outcome {
            Ok(()) => {
                list.ticked.remove(&index);
                list.taken.insert(index);
            }
            Err(err) => failed.push((title, err)),
        }
    }
    let mut text = String::new();
    if let Some((_, downloader)) = downloads.first() {
        out.watch().await;
        let _ = write!(
            text,
            "✅ 已交给 {} 下载 {} 项",
            esc(downloader),
            downloads.len()
        );
        // Telegram refuses messages over 4096 characters.
        for (title, _) in downloads.iter().take(20) {
            let _ = write!(text, "\n<code>{}</code>", esc(title));
        }
        if downloads.len() > 20 {
            text.push_str("\n…");
        }
        text.push_str("\n完成后自动整理入库");
    }
    if !rapids.is_empty() {
        out.watch().await;
        if !text.is_empty() {
            text.push('\n');
        }
        let _ = write!(text, "✅ 已加入 115 秒传队列 {} 项", rapids.len());
        for (title, count) in rapids.iter().take(20) {
            let _ = write!(text, "\n<code>{}</code>（{count} 个文件）", esc(title));
        }
        if rapids.len() > 20 {
            text.push_str("\n…");
        }
        text.push_str("\n完成后自动整理入库");
    }
    for (title, err) in failed.iter().take(10) {
        if !text.is_empty() {
            text.push('\n');
        }
        let _ = write!(text, "⚠️ {}：{}", esc(title), esc(&shorten(err, 120)));
    }
    if failed.len() > 10 {
        let _ = write!(text, "\n…共 {} 项失败", failed.len());
    }
    if !text.is_empty() {
        out.say(text).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use meridian_plugin_host::ResourceCandidate;
    use serde_json::json;

    use super::*;
    use crate::resource_search::FoundRelease;

    fn list(n: usize) -> Picker {
        let releases = (0..n)
            .map(|i| FoundRelease {
                matched: true,
                candidate: serde_json::from_value::<ResourceCandidate>(json!({
                    "id": i.to_string(),
                    "title": format!("Show - {:02}", i + 1),
                    "extra": { "unlock_points": 3, "unlocked": i == 0 }
                }))
                .unwrap(),
            })
            .collect();
        Picker::new(
            "《Show》".to_owned(),
            None,
            SourceResults {
                instance_id: Uuid::nil(),
                name: "蜜柑计划".to_owned(),
                unit: "魔力".to_owned(),
                releases,
                error: None,
            },
        )
    }

    #[test]
    fn ticks_survive_paging_and_add_up() {
        let mut p = list(24);
        p.apply(Pick::Toggle { index: 0 });
        p.apply(Pick::Toggle { index: 1 });
        p.apply(Pick::Page { page: 1 });
        p.apply(Pick::TogglePage);
        assert_eq!(p.ticked.len(), 12);
        let rows = p.buttons(Uuid::nil());
        // Two rows of numbers, paging, take.
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0][0].0, "✅ 11");
        assert_eq!(rows[2].len(), 3);
        assert_eq!(
            rows[3][0].0, "📥 获取所选 12 项 · 33 魔力",
            "the unlocked release costs nothing"
        );
        p.apply(Pick::TogglePage);
        p.apply(Pick::Toggle { index: 0 });
        assert_eq!(p.ticked.iter().copied().collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn presses_out_of_range_are_harmless() {
        let mut p = list(3);
        p.apply(Pick::Toggle { index: 9 });
        p.apply(Pick::Page { page: 9 });
        assert!(p.ticked.is_empty());
        assert_eq!(p.page, 0);
        assert_eq!(p.buttons(Uuid::nil()).len(), 2, "no take button yet");
    }
}
