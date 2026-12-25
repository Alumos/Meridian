//! Time-based triggers: every N minutes, daily at `HH:MM`, or weekly on a weekday, all in the
//! server's local time zone (`TZ`).

use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use serde::{Deserialize, Serialize};

/// Shortest allowed interval, to keep 115 and `TMDb` calls polite.
pub const MIN_INTERVAL_MINUTES: u32 = 5;
const MAX_INTERVAL_MINUTES: u32 = 7 * 24 * 60;

/// A `trigger.schedule` node's configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Schedule {
    Interval {
        minutes: u32,
    },
    Daily {
        at: String,
    },
    /// `weekday` 1 = Monday … 7 = Sunday.
    Weekly {
        weekday: u8,
        at: String,
    },
}

impl Schedule {
    /// Checks ranges and the `HH:MM` format.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Interval { minutes } => {
                if (MIN_INTERVAL_MINUTES..=MAX_INTERVAL_MINUTES).contains(minutes) {
                    Ok(())
                } else {
                    Err(format!("间隔需在 {MIN_INTERVAL_MINUTES} 分钟到 7 天之间"))
                }
            }
            Self::Daily { at } => parse_hhmm(at).map(|_| ()),
            Self::Weekly { weekday, at } => {
                if !(1..=7).contains(weekday) {
                    return Err("星期需为 1（周一）到 7（周日）".to_owned());
                }
                parse_hhmm(at).map(|_| ())
            }
        }
    }

    /// First firing time strictly after `after`, wall-clock times read in `tz`.
    #[must_use]
    pub fn next_after(&self, after: Timestamp, tz: &TimeZone) -> Option<Timestamp> {
        match self {
            Self::Interval { minutes } => after.checked_add(i64::from(*minutes).minutes()).ok(),
            Self::Daily { at } => {
                let time = parse_hhmm(at).ok()?;
                let today = tz.to_datetime(after).date();
                (0..3).find_map(|d| fire_on(today.checked_add(d.days()).ok()?, time, tz, after))
            }
            Self::Weekly { weekday, at } => {
                let time = parse_hhmm(at).ok()?;
                let today = tz.to_datetime(after).date();
                (0..15).find_map(|d| {
                    let day = today.checked_add(d.days()).ok()?;
                    (day.weekday().to_monday_one_offset() == i8::try_from(*weekday).ok()?)
                        .then_some(())?;
                    fire_on(day, time, tz, after)
                })
            }
        }
    }

    /// First firing time strictly after `now` using the server's local time zone (`TZ`).
    #[must_use]
    pub fn next_run_after(&self, now: time::OffsetDateTime) -> Option<time::OffsetDateTime> {
        let after = Timestamp::from_nanosecond(now.unix_timestamp_nanos()).ok()?;
        let next = self.next_after(after, &TimeZone::system())?;
        time::OffsetDateTime::from_unix_timestamp_nanos(next.as_nanosecond()).ok()
    }

    /// Short Chinese description, e.g. `每天 04:00`.
    #[must_use]
    pub fn summary(&self) -> String {
        const DAYS: [&str; 7] = ["一", "二", "三", "四", "五", "六", "日"];
        match self {
            Self::Interval { minutes } if minutes % 60 == 0 => format!("每 {} 小时", minutes / 60),
            Self::Interval { minutes } => format!("每 {minutes} 分钟"),
            Self::Daily { at } => format!("每天 {at}"),
            Self::Weekly { weekday, at } => {
                let day = DAYS
                    .get(usize::from(weekday.saturating_sub(1)))
                    .unwrap_or(&"?");
                format!("每周{day} {at}")
            }
        }
    }
}

fn fire_on(day: Date, time: Time, tz: &TimeZone, after: Timestamp) -> Option<Timestamp> {
    let ts = tz.to_timestamp(day.to_datetime(time)).ok()?;
    (ts > after).then_some(ts)
}

fn parse_hhmm(raw: &str) -> Result<Time, String> {
    let err = || format!("时间需为 HH:MM 格式，例如 04:00（收到 {raw}）");
    let (h, m) = raw.trim().split_once(':').ok_or_else(err)?;
    let h: i8 = h.parse().map_err(|_| err())?;
    let m: i8 = m.parse().map_err(|_| err())?;
    Time::new(h, m, 0, 0).map_err(|_| err())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shanghai() -> TimeZone {
        TimeZone::get("Asia/Shanghai").expect("bundled tzdb")
    }

    fn ts(s: &str) -> Timestamp {
        s.parse().expect("timestamp")
    }

    #[test]
    fn daily_fires_today_or_tomorrow_in_local_time() {
        let s = Schedule::Daily {
            at: "04:00".to_owned(),
        };
        // 2026-12-04 01:00 Shanghai = 2026-12-03T17:00Z → today 04:00 local = 20:00Z.
        assert_eq!(
            s.next_after(ts("2026-12-03T17:00:00Z"), &shanghai()),
            Some(ts("2026-12-03T20:00:00Z"))
        );
        // Exactly at the firing time → next day.
        assert_eq!(
            s.next_after(ts("2026-12-03T20:00:00Z"), &shanghai()),
            Some(ts("2026-12-04T20:00:00Z"))
        );
    }

    #[test]
    fn weekly_finds_the_next_matching_weekday() {
        // 2026-12-04 is a Friday; Sunday 04:30 Shanghai is 2026-12-05T20:30Z.
        let s = Schedule::Weekly {
            weekday: 7,
            at: "04:30".to_owned(),
        };
        assert_eq!(
            s.next_after(ts("2026-12-04T03:00:00Z"), &shanghai()),
            Some(ts("2026-12-05T20:30:00Z"))
        );
    }

    #[test]
    fn interval_and_validation() {
        let s = Schedule::Interval { minutes: 90 };
        assert_eq!(
            s.next_after(ts("2026-12-04T00:00:00Z"), &TimeZone::UTC),
            Some(ts("2026-12-04T01:30:00Z"))
        );
        assert_eq!(s.summary(), "每 90 分钟");
        assert!(Schedule::Interval { minutes: 1 }.validate().is_err());
        assert!(
            Schedule::Daily {
                at: "25:00".to_owned()
            }
            .validate()
            .is_err()
        );
        assert!(
            Schedule::Weekly {
                weekday: 8,
                at: "01:00".to_owned()
            }
            .validate()
            .is_err()
        );
        let parsed: Schedule =
            serde_json::from_str(r#"{"mode":"daily","at":"03:15"}"#).expect("json");
        assert_eq!(parsed.summary(), "每天 03:15");
    }
}
