//! What check-ins and unlocks did to the RE0 balance. RE0 offers no history to apps, so the
//! plugin keeps its own; whatever else moved the balance shows up as one entry the next time
//! the balance is read.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Entries kept; with titles cut to [`MAX_TITLE`] they stay well below the 64 KiB value limit.
const MAX_ENTRIES: usize = 120;
const MAX_TITLE: usize = 80;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Unix seconds.
    pub at: i64,
    pub title: String,
    pub points: i64,
    pub balance: Option<i64>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Ledger {
    /// The RE0 account the entries belong to.
    account: String,
    balance: Option<i64>,
    /// Newest first.
    entries: Vec<Entry>,
}

/// The connected account as `/me` describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub id: String,
    pub name: String,
    pub points: Option<i64>,
}

impl Account {
    pub fn of(me: &Value) -> Self {
        let text = |k: &str| match me.get(k) {
            Some(Value::String(s)) => Some(s.trim().to_owned()).filter(|s| !s.is_empty()),
            Some(Value::Number(n)) => Some(n.to_string()),
            _ => None,
        };
        let name = ["nickname", "username", "name"].into_iter().find_map(text);
        Self {
            id: text("id").or_else(|| name.clone()).unwrap_or_default(),
            name: name.unwrap_or_default(),
            points: me.get("points").and_then(Value::as_i64),
        }
    }
}

impl Ledger {
    pub fn parse(raw: Option<&[u8]>) -> Self {
        raw.and_then(|b| serde_json::from_slice(b).ok())
            .unwrap_or_default()
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }

    /// Takes over the balance RE0 reports; another account starts a new history.
    pub fn settle(&mut self, me: &Account, now: i64) {
        if self.account != me.id {
            if !self.account.is_empty() {
                self.entries.clear();
                self.balance = None;
            }
            self.account.clone_from(&me.id);
        }
        let Some(live) = me.points else { return };
        if let Some(known) = self.balance
            && known != live
        {
            self.balance = Some(live);
            self.push("RE0 站内变动", live - known, now);
        }
        self.balance = Some(live);
    }

    /// Books points won or spent.
    pub fn book(&mut self, title: &str, points: i64, now: i64) {
        self.balance = self.balance.map(|b| b + points);
        self.push(title, points, now);
    }

    fn push(&mut self, title: &str, points: i64, now: i64) {
        let entry = Entry {
            at: now,
            title: title.chars().take(MAX_TITLE).collect(),
            points,
            balance: self.balance,
        };
        self.entries.insert(0, entry);
        self.entries.truncate(MAX_ENTRIES);
    }

    /// What the settings window shows; `error` says why the balance could not be read.
    pub fn view(&self, me: Result<&Account, String>, url: Option<&str>) -> Value {
        json!({
            "account": me.as_ref().ok().map(|a| &a.name),
            "balance": me.as_ref().ok().and_then(|a| a.points),
            "error": me.err(),
            "history": self.entries,
            "url": url,
        })
    }
}

/// Points an unlock cost: the listed price unless the release was owned already.
pub fn unlock_cost(payload: &Value, reply: &Value) -> i64 {
    let extra = payload.get("extra");
    let flag = |v: Option<&Value>| v.and_then(Value::as_bool) == Some(true);
    if flag(reply.get("already_owned")) || flag(extra.and_then(|e| e.get("unlocked"))) {
        return 0;
    }
    extra
        .and_then(|e| e.get("unlock_points"))
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .max(0)
}

/// Outcome of a check-in reply: points won, or `None` when it was done earlier today. The
/// balance before and after tells a loss for certain; the reply only promises points won.
pub fn checkin_points(reply: &Value, before: Option<i64>, after: Option<i64>) -> Option<i64> {
    let done = reply.get("checked_in").and_then(Value::as_bool);
    let points = match before.zip(after) {
        Some((b, a)) => a - b,
        None => reply.get("points").and_then(Value::as_i64).unwrap_or(0),
    };
    // Without the flag, an unchanged balance means today's check-in was done before.
    done.unwrap_or(points != 0).then_some(points)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn me(id: &str, points: i64) -> Account {
        Account::of(&json!({ "id": id, "username": "alice", "points": points }))
    }

    #[test]
    fn history_explains_the_balance() {
        let mut l = Ledger::default();
        l.settle(&me("7", 40), 1);
        assert!(l.entries.is_empty(), "the first balance is no change");
        l.book("沙丘", -5, 2);
        l.settle(&me("7", 35), 3);
        assert_eq!(l.entries.len(), 1);
        assert_eq!(l.entries[0].balance, Some(35));

        l.settle(&me("7", 30), 4);
        assert_eq!((l.entries[0].points, l.entries[0].balance), (-5, Some(30)));
        assert_eq!(l.entries[0].title, "RE0 站内变动");

        let mut l = Ledger::parse(Some(&l.to_bytes()));
        assert_eq!(l.entries.len(), 2);
        l.settle(&me("8", 99), 5);
        assert!(l.entries.is_empty(), "another account");
        assert_eq!(l.balance, Some(99));
    }

    #[test]
    fn history_stays_small() {
        let mut l = Ledger::default();
        for i in 0..500 {
            l.book(&"长".repeat(300), -1, i);
        }
        assert_eq!(l.entries.len(), MAX_ENTRIES);
        assert_eq!(l.entries[0].at, 499);
        assert!(l.to_bytes().len() < 64 * 1024);
        assert!(Ledger::parse(Some(b"broken")).entries.is_empty());
    }

    #[test]
    fn unlocks_cost_their_price_once() {
        let payload = json!({ "extra": { "unlock_points": 5, "unlocked": false } });
        assert_eq!(unlock_cost(&payload, &json!({ "already_owned": false })), 5);
        assert_eq!(unlock_cost(&payload, &json!({ "already_owned": true })), 0);
        let owned = json!({ "extra": { "unlock_points": 5, "unlocked": true } });
        assert_eq!(unlock_cost(&owned, &json!({})), 0);
        assert_eq!(unlock_cost(&json!({ "id": "a" }), &json!({})), 0);
    }

    #[test]
    fn checkins_report_losses_and_repeats() {
        let won = json!({ "checked_in": true, "points": 8 });
        assert_eq!(checkin_points(&won, None, None), Some(8));
        assert_eq!(checkin_points(&won, Some(40), Some(48)), Some(8));
        let lost = json!({ "checked_in": true, "points": 0 });
        assert_eq!(checkin_points(&lost, Some(40), Some(28)), Some(-12));
        let again = json!({ "checked_in": false, "points": 0 });
        assert_eq!(checkin_points(&again, Some(40), Some(40)), None);
        assert_eq!(checkin_points(&json!({}), Some(40), Some(40)), None);
        assert_eq!(checkin_points(&json!({}), Some(40), Some(46)), Some(6));
    }
}
