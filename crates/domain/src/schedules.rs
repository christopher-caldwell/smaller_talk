//! Scheduled tasks: a saved prompt the app runs as a new chat at the times a cadence names.
//!
//! Cadences are presets in local time. A time that does not exist on a daylight-saving day
//! moves to the next valid minute; a time that occurs twice runs on its first occurrence only.
use crate::ExecutionSettings;
use chrono::{
    DateTime, Datelike, Duration, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc,
    Weekday,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// How many run chats a new schedule keeps.
pub const DEFAULT_KEEP_RUNS: u32 = 10;
/// How long a run may take, waiting for the user included, before it is stopped.
pub const DEFAULT_DEADLINE_MINUTES: u32 = 30;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Cadence {
    /// At `minute` past every `hours`th hour of the local day, counted from midnight.
    EveryHours {
        hours: u8,
        minute: u8,
    },
    Daily {
        hour: u8,
        minute: u8,
    },
    /// Monday to Friday.
    Weekdays {
        hour: u8,
        minute: u8,
    },
    /// `weekday` counts from Monday, 0, to Sunday, 6.
    Weekly {
        weekday: u8,
        hour: u8,
        minute: u8,
    },
}

impl Default for Cadence {
    fn default() -> Self {
        Self::Daily { hour: 9, minute: 0 }
    }
}

fn weekday_from(index: u8) -> Weekday {
    match index {
        0 => Weekday::Mon,
        1 => Weekday::Tue,
        2 => Weekday::Wed,
        3 => Weekday::Thu,
        4 => Weekday::Fri,
        5 => Weekday::Sat,
        _ => Weekday::Sun,
    }
}

pub const WEEKDAY_NAMES: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

impl Cadence {
    pub fn validate(&self) -> Result<(), &'static str> {
        let (hour, minute) = self.time();
        if minute >= 60 || hour >= 24 {
            return Err("Choose a time between 00:00 and 23:59.");
        }
        match *self {
            Self::EveryHours { hours, .. } if !(1..=24).contains(&hours) => {
                Err("Choose between 1 and 24 hours.")
            }
            Self::Weekly { weekday, .. } if weekday >= 7 => Err("Choose a day of the week."),
            _ => Ok(()),
        }
    }

    /// The hour and minute of the day it runs at (the first run of the day, for every N hours).
    pub fn time(&self) -> (u8, u8) {
        match *self {
            Self::EveryHours { minute, .. } => (0, minute),
            Self::Daily { hour, minute }
            | Self::Weekdays { hour, minute }
            | Self::Weekly { hour, minute, .. } => (hour, minute),
        }
    }

    pub fn label(&self) -> String {
        let (hour, minute) = self.time();
        match *self {
            Self::EveryHours { hours: 1, minute } => format!("Every hour at :{minute:02}"),
            Self::EveryHours { hours, minute } => format!("Every {hours} hours at :{minute:02}"),
            Self::Daily { .. } => format!("Daily at {hour:02}:{minute:02}"),
            Self::Weekdays { .. } => format!("Weekdays at {hour:02}:{minute:02}"),
            Self::Weekly { weekday, .. } => format!(
                "{}s at {hour:02}:{minute:02}",
                WEEKDAY_NAMES[usize::from(weekday.min(6))]
            ),
        }
    }

    /// The local times on `date` this cadence runs at, earliest first.
    fn times_on(&self, date: NaiveDate) -> Vec<NaiveTime> {
        let at = |hour: u8, minute: u8| {
            NaiveTime::from_hms_opt(u32::from(hour), u32::from(minute), 0).into_iter()
        };
        match *self {
            Self::EveryHours { hours, minute } => (0..24u8)
                .step_by(usize::from(hours.max(1)))
                .flat_map(|hour| at(hour, minute))
                .collect(),
            Self::Daily { hour, minute } => at(hour, minute).collect(),
            Self::Weekdays { hour, minute } => {
                if date.weekday().num_days_from_monday() < 5 {
                    at(hour, minute).collect()
                } else {
                    Vec::new()
                }
            }
            Self::Weekly {
                weekday,
                hour,
                minute,
            } => {
                if date.weekday() == weekday_from(weekday) {
                    at(hour, minute).collect()
                } else {
                    Vec::new()
                }
            }
        }
    }

    /// The first time this cadence is due strictly after `after`, read in `zone`.
    pub fn next_due<Tz: TimeZone>(&self, after: DateTime<Utc>, zone: &Tz) -> DateTime<Utc> {
        let today = after.with_timezone(zone).date_naive();
        // From the day before, in case the zone's offset puts `after` early in a local day.
        for offset in -1..=8 {
            let date = today + Duration::days(offset);
            for time in self.times_on(date) {
                if let Some(due) = resolve(zone, date.and_time(time))
                    && due > after
                {
                    return due;
                }
            }
        }
        // Unreachable for a valid cadence: every preset runs at least once a week.
        after + Duration::days(1)
    }
}

/// A local time as UTC: the first occurrence of a repeated time, and the next valid minute
/// for one skipped by a daylight-saving change.
fn resolve<Tz: TimeZone>(zone: &Tz, mut local: NaiveDateTime) -> Option<DateTime<Utc>> {
    for _ in 0..=24 * 60 {
        match zone.from_local_datetime(&local) {
            LocalResult::Single(time) => return Some(time.with_timezone(&Utc)),
            LocalResult::Ambiguous(first, second) => {
                return Some(first.with_timezone(&Utc).min(second.with_timezone(&Utc)));
            }
            LocalResult::None => local += Duration::minutes(1),
        }
    }
    None
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Schedule {
    pub id: Uuid,
    pub title: String,
    pub prompt: String,
    /// The project whose folder each run uses; `None` is the folder the app was launched in.
    pub project_id: Option<String>,
    /// Provider, model, effort and the permission mode for that provider. Never Plan mode.
    pub execution: ExecutionSettings,
    pub cadence: Cadence,
    pub enabled: bool,
    /// `None` while the schedule is off.
    pub next_due_at: Option<DateTime<Utc>>,
    pub keep_runs: u32,
    pub deadline_minutes: u32,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum RunOutcome {
    Completed,
    Failed,
    /// The user stopped it.
    Stopped,
    /// Stopped at its deadline.
    TimedOut,
    /// Due while the app was closed, the Mac asleep, or the setting off.
    Missed,
    /// Cut short by quitting the app. Not retried.
    Interrupted,
    /// Due while the schedule's previous run was still going.
    Skipped,
}

impl RunOutcome {
    pub const ALL: [Self; 7] = [
        Self::Completed,
        Self::Failed,
        Self::Stopped,
        Self::TimedOut,
        Self::Missed,
        Self::Interrupted,
        Self::Skipped,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
            Self::TimedOut => "timed_out",
            Self::Missed => "missed",
            Self::Interrupted => "interrupted",
            Self::Skipped => "skipped",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|outcome| outcome.key() == key)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Completed => "Completed",
            Self::Failed => "Failed",
            Self::Stopped => "Stopped",
            Self::TimedOut => "Timed out",
            Self::Missed => "Missed",
            Self::Interrupted => "Interrupted",
            Self::Skipped => "Skipped",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScheduleRun {
    pub id: Uuid,
    pub schedule_id: Uuid,
    /// `None` for a run that made no chat, or whose chat was deleted.
    pub chat_id: Option<Uuid>,
    pub due_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    /// `None` while the run is going.
    pub outcome: Option<RunOutcome>,
    pub detail: Option<String>,
}

/// A chat a schedule started, for the "Started by schedule" caption.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScheduledChat {
    pub chat_id: Uuid,
    pub schedule_id: Uuid,
    pub schedule_title: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{FixedOffset, NaiveDate, Offset};

    /// UTC-5, and UTC-4 from 2026-03-08 02:00 to 2026-11-01 02:00 local, as in New York.
    #[derive(Clone, Copy, Debug)]
    struct Eastern;

    fn dst() -> (DateTime<Utc>, DateTime<Utc>) {
        (
            Utc.with_ymd_and_hms(2026, 3, 8, 7, 0, 0).unwrap(),
            Utc.with_ymd_and_hms(2026, 11, 1, 6, 0, 0).unwrap(),
        )
    }

    fn offset_at(utc: &NaiveDateTime) -> FixedOffset {
        let (start, end) = dst();
        let utc = utc.and_utc();
        FixedOffset::west_opt(if utc >= start && utc < end { 4 } else { 5 } * 3600).unwrap()
    }

    impl TimeZone for Eastern {
        type Offset = FixedOffset;
        fn from_offset(_: &FixedOffset) -> Self {
            Eastern
        }
        fn offset_from_local_date(&self, _: &NaiveDate) -> LocalResult<FixedOffset> {
            unimplemented!()
        }
        fn offset_from_local_datetime(&self, local: &NaiveDateTime) -> LocalResult<FixedOffset> {
            let valid: Vec<FixedOffset> = [4, 5]
                .into_iter()
                .map(|h| FixedOffset::west_opt(h * 3600).unwrap())
                .filter(|offset| {
                    let utc = *local - Duration::seconds(i64::from(offset.fix().local_minus_utc()));
                    offset_at(&utc) == *offset
                })
                .collect();
            match valid.as_slice() {
                [] => LocalResult::None,
                [one] => LocalResult::Single(*one),
                [a, b] => LocalResult::Ambiguous(*a, *b),
                _ => unreachable!(),
            }
        }
        fn offset_from_utc_date(&self, _: &NaiveDate) -> FixedOffset {
            unimplemented!()
        }
        fn offset_from_utc_datetime(&self, utc: &NaiveDateTime) -> FixedOffset {
            offset_at(utc)
        }
    }

    fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap()
    }

    fn local(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
        Eastern
            .with_ymd_and_hms(y, mo, d, h, mi, 0)
            .earliest()
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn daily_runs_at_its_local_time_after_the_given_moment() {
        let daily = Cadence::Daily { hour: 9, minute: 0 };
        let at_nine = local(2026, 6, 10, 9, 0);
        assert_eq!(daily.next_due(local(2026, 6, 10, 8, 0), &Eastern), at_nine);
        // Strictly after: the run that just fired is not due again.
        assert_eq!(daily.next_due(at_nine, &Eastern), local(2026, 6, 11, 9, 0));
        assert_eq!(daily.next_due(at_nine, &Utc), utc(2026, 6, 11, 9, 0));
    }

    #[test]
    fn weekdays_skip_the_weekend_and_weekly_waits_for_its_day() {
        // 2026-06-12 is a Friday.
        let weekdays = Cadence::Weekdays {
            hour: 7,
            minute: 30,
        };
        assert_eq!(
            weekdays.next_due(utc(2026, 6, 12, 8, 0), &Utc),
            utc(2026, 6, 15, 7, 30)
        );
        let wednesdays = Cadence::Weekly {
            weekday: 2,
            hour: 18,
            minute: 0,
        };
        assert_eq!(
            wednesdays.next_due(utc(2026, 6, 12, 8, 0), &Utc),
            utc(2026, 6, 17, 18, 0)
        );
        assert_eq!(
            wednesdays.next_due(utc(2026, 6, 17, 17, 59), &Utc),
            utc(2026, 6, 17, 18, 0)
        );
    }

    #[test]
    fn every_n_hours_counts_from_local_midnight() {
        let every = Cadence::EveryHours {
            hours: 6,
            minute: 15,
        };
        assert_eq!(
            every.next_due(utc(2026, 6, 12, 6, 15), &Utc),
            utc(2026, 6, 12, 12, 15)
        );
        assert_eq!(
            every.next_due(utc(2026, 6, 12, 18, 16), &Utc),
            utc(2026, 6, 13, 0, 15)
        );
        // Five does not divide the day: the count starts again at midnight.
        let five = Cadence::EveryHours {
            hours: 5,
            minute: 0,
        };
        assert_eq!(
            five.next_due(utc(2026, 6, 12, 20, 0), &Utc),
            utc(2026, 6, 13, 0, 0)
        );
    }

    #[test]
    fn a_time_skipped_by_daylight_saving_moves_to_the_next_valid_minute() {
        // 02:30 does not exist on 2026-03-08: clocks go from 02:00 to 03:00.
        let daily = Cadence::Daily {
            hour: 2,
            minute: 30,
        };
        let due = daily.next_due(local(2026, 3, 7, 12, 0), &Eastern);
        assert_eq!(due, local(2026, 3, 8, 3, 0));
        assert_eq!(due, utc(2026, 3, 8, 7, 0));
        // And the day after is back to 02:30.
        assert_eq!(daily.next_due(due, &Eastern), local(2026, 3, 9, 2, 30));
        // Every hour on the hour: 02:00 becomes 03:00 and runs once, not twice.
        let hourly = Cadence::EveryHours {
            hours: 1,
            minute: 0,
        };
        let first = hourly.next_due(local(2026, 3, 8, 1, 30), &Eastern);
        assert_eq!(first, utc(2026, 3, 8, 7, 0));
        assert_eq!(hourly.next_due(first, &Eastern), utc(2026, 3, 8, 8, 0));
    }

    #[test]
    fn a_time_that_occurs_twice_runs_on_the_first_occurrence_only() {
        // 01:30 happens twice on 2026-11-01: at 05:30 and 06:30 UTC.
        let daily = Cadence::Daily {
            hour: 1,
            minute: 30,
        };
        let due = daily.next_due(local(2026, 10, 31, 12, 0), &Eastern);
        assert_eq!(due, utc(2026, 11, 1, 5, 30));
        let next = daily.next_due(due, &Eastern);
        assert_eq!(next, local(2026, 11, 2, 1, 30));
        assert_eq!(next, utc(2026, 11, 2, 6, 30));
    }

    #[test]
    fn cadences_round_trip_and_validate() {
        for cadence in [
            Cadence::EveryHours {
                hours: 3,
                minute: 5,
            },
            Cadence::Daily { hour: 9, minute: 0 },
            Cadence::Weekdays { hour: 8, minute: 1 },
            Cadence::Weekly {
                weekday: 6,
                hour: 23,
                minute: 59,
            },
        ] {
            let text = serde_json::to_string(&cadence).unwrap();
            assert_eq!(serde_json::from_str::<Cadence>(&text).unwrap(), cadence);
            assert!(cadence.validate().is_ok());
        }
        assert_eq!(
            serde_json::to_string(&Cadence::Daily { hour: 9, minute: 0 }).unwrap(),
            r#"{"kind":"daily","hour":9,"minute":0}"#
        );
        assert!(
            Cadence::Daily {
                hour: 24,
                minute: 0
            }
            .validate()
            .is_err()
        );
        assert!(
            Cadence::EveryHours {
                hours: 0,
                minute: 0
            }
            .validate()
            .is_err()
        );
        assert_eq!(
            Cadence::Weekly {
                weekday: 0,
                hour: 9,
                minute: 5
            }
            .label(),
            "Mondays at 09:05"
        );
        for outcome in RunOutcome::ALL {
            assert_eq!(RunOutcome::from_key(outcome.key()), Some(outcome));
        }
    }
}
