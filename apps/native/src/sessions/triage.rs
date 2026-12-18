//! The Triage view's words for time: a row's short age ("4m", "Tue"), a
//! Later row's wake time ("until 9:00"), and the Do later presets. Pure:
//! every function takes the time zone's "now", so tests pin it.
use chrono::{DateTime, Datelike, Duration, NaiveTime, TimeZone};

/// A short age for a row's line 1: `"now"`, `"4m"`, `"2h"`, then the
/// weekday within a week (`"Tue"`), then the date (`"Mar 3"`).
pub fn age<Tz: TimeZone>(at: i64, now: &DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let minutes = (now.timestamp_millis() - at) / 60_000;
    match minutes {
        ..1 => "now".into(),
        1..=59 => format!("{minutes}m"),
        60..1440 => format!("{}h", minutes / 60),
        _ => match local(at, now) {
            Some(then) if minutes < 7 * 1440 => then.format("%a").to_string(),
            Some(then) => then.format("%b %-d").to_string(),
            None => String::new(),
        },
    }
}

/// When a Later row comes back: its time today (`"9:00"`), its weekday
/// within a week (`"Tue"`), else its date (`"Mar 3"`); `None` until it is
/// brought back by hand.
pub fn wake<Tz: TimeZone>(until: Option<i64>, now: &DateTime<Tz>, twelve_hour: bool) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let Some(then) = until.and_then(|until| local(until, now)) else {
        return "until brought back".into();
    };
    if then.date_naive() == now.date_naive() {
        then.format(if twelve_hour { "%-I:%M %p" } else { "%-H:%M" })
            .to_string()
    } else if then.date_naive() - now.date_naive() < Duration::days(7) {
        then.format("%a").to_string()
    } else {
        then.format("%b %-d").to_string()
    }
}

/// A Later row's line-1 time: `"until 9:00"`, `"until Tue"`.
pub fn until_label<Tz: TimeZone>(
    until: Option<i64>,
    now: &DateTime<Tz>,
    twelve_hour: bool,
) -> String
where
    Tz::Offset: std::fmt::Display,
{
    match until {
        Some(_) => format!("until {}", wake(until, now, twelve_hour)),
        None => "until brought back".into(),
    }
}

/// The Status view's muted tag for a lineage set aside: `"Later · 9:00"`.
pub fn later_tag<Tz: TimeZone>(until: Option<i64>, now: &DateTime<Tz>, twelve_hour: bool) -> String
where
    Tz::Offset: std::fmt::Display,
{
    match until {
        Some(_) => format!("Later · {}", wake(until, now, twelve_hour)),
        None => "Later".into(),
    }
}

fn local<Tz: TimeZone>(at: i64, now: &DateTime<Tz>) -> Option<DateTime<Tz>> {
    DateTime::from_timestamp_millis(at).map(|t| t.with_timezone(&now.timezone()))
}

/// Do later's choices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaterPreset {
    Hour,
    /// 18:00 today; not offered once it has passed.
    Evening,
    /// 09:00 tomorrow.
    Tomorrow,
    /// 09:00 next Monday: the Monday after today, so on a Sunday it is
    /// tomorrow and on a Monday a week ahead.
    NextWeek,
    /// Until brought back by hand.
    Open,
}

impl LaterPreset {
    pub const ALL: [Self; 5] = [
        Self::Hour,
        Self::Evening,
        Self::Tomorrow,
        Self::NextWeek,
        Self::Open,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Hour => "In 1 hour",
            Self::Evening => "This evening",
            Self::Tomorrow => "Tomorrow",
            Self::NextWeek => "Next week",
            Self::Open => "Until I bring it back",
        }
    }

    /// The `until` to send (ms; `Some(None)` for until brought back), or
    /// `None` when this choice is not offered now: its time has passed, or
    /// the local clock skips it (a daylight-saving gap).
    pub fn until<Tz: TimeZone>(self, now: &DateTime<Tz>) -> Option<Option<i64>> {
        let at = |days: i64, hour: u32| {
            let day = now.date_naive() + Duration::days(days);
            let time = NaiveTime::from_hms_opt(hour, 0, 0)?;
            now.timezone()
                .from_local_datetime(&day.and_time(time))
                .earliest()
                .map(|t| t.timestamp_millis())
        };
        let now_ms = now.timestamp_millis();
        let until = match self {
            Self::Hour => Some(now_ms + 3_600_000),
            Self::Evening => at(0, 18),
            Self::Tomorrow => at(1, 9),
            Self::NextWeek => {
                let ahead = 7 - i64::from(now.weekday().num_days_from_monday());
                at(ahead, 9)
            }
            Self::Open => return Some(None),
        };
        until.filter(|until| *until > now_ms).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{FixedOffset, Utc};

    fn at(text: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(text).unwrap()
    }

    #[test]
    fn ages_shorten_with_distance() {
        // Thursday 2026-12-17 15:00 at UTC+2.
        let now = at("2026-12-17T15:00:00+02:00");
        let ms = |text: &str| at(text).timestamp_millis();
        assert_eq!(age(ms("2026-12-17T14:59:40+02:00"), &now), "now");
        assert_eq!(age(ms("2026-12-17T14:56:00+02:00"), &now), "4m");
        assert_eq!(age(ms("2026-12-17T12:30:00+02:00"), &now), "2h");
        assert_eq!(age(ms("2026-12-15T09:00:00+02:00"), &now), "Tue");
        assert_eq!(age(ms("2026-03-03T09:00:00+02:00"), &now), "Mar 3");
        // A clock a little ahead of this one still reads as now.
        assert_eq!(age(ms("2026-12-17T15:01:00+02:00"), &now), "now");
    }

    #[test]
    fn wake_times_name_the_clock_today_then_the_day() {
        let now = at("2026-12-17T08:00:00+02:00");
        let ms = |text: &str| Some(at(text).timestamp_millis());
        assert_eq!(
            until_label(ms("2026-12-17T09:00:00+02:00"), &now, false),
            "until 9:00"
        );
        assert_eq!(
            until_label(ms("2026-12-17T21:30:00+02:00"), &now, true),
            "until 9:30 PM"
        );
        assert_eq!(
            until_label(ms("2026-12-22T09:00:00+02:00"), &now, false),
            "until Tue"
        );
        assert_eq!(
            until_label(ms("2027-01-05T09:00:00+02:00"), &now, false),
            "until Jan 5"
        );
        assert_eq!(until_label(None, &now, false), "until brought back");
        assert_eq!(
            later_tag(ms("2026-12-17T09:00:00+02:00"), &now, false),
            "Later · 9:00"
        );
        assert_eq!(later_tag(None, &now, false), "Later");
    }

    #[test]
    fn presets_land_on_their_local_times_and_evening_hides_once_past() {
        // Thursday afternoon.
        let now = at("2026-12-17T15:20:00+02:00");
        let local = |preset: LaterPreset| {
            preset
                .until(&now)
                .unwrap()
                .map(|ms| local(ms, &now).unwrap().to_rfc3339())
        };
        assert_eq!(
            LaterPreset::Hour.until(&now),
            Some(Some(now.timestamp_millis() + 3_600_000))
        );
        assert_eq!(
            local(LaterPreset::Evening).unwrap(),
            "2026-12-17T18:00:00+02:00"
        );
        assert_eq!(
            local(LaterPreset::Tomorrow).unwrap(),
            "2026-12-18T09:00:00+02:00"
        );
        assert_eq!(
            local(LaterPreset::NextWeek).unwrap(),
            "2026-12-21T09:00:00+02:00"
        );
        assert_eq!(LaterPreset::Open.until(&now), Some(None));
        let late = at("2026-12-17T19:00:00+02:00");
        assert_eq!(LaterPreset::Evening.until(&late), None);
        // On a Sunday, next week starts tomorrow.
        let sunday = Utc.with_ymd_and_hms(2026, 12, 20, 22, 0, 0).unwrap();
        assert_eq!(
            LaterPreset::NextWeek.until(&sunday),
            Some(Some(
                Utc.with_ymd_and_hms(2026, 12, 21, 9, 0, 0)
                    .unwrap()
                    .timestamp_millis()
            ))
        );
        // On a Monday, next week is the Monday after.
        let monday = Utc.with_ymd_and_hms(2026, 12, 21, 10, 0, 0).unwrap();
        assert_eq!(
            LaterPreset::NextWeek.until(&monday),
            Some(Some(
                Utc.with_ymd_and_hms(2026, 12, 28, 9, 0, 0)
                    .unwrap()
                    .timestamp_millis()
            ))
        );
    }
}
