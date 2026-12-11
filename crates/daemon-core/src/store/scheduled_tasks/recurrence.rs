use chrono::{DateTime, Datelike, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(crate) enum Recurrence {
    Daily {
        #[schemars(with = "String")]
        #[cfg_attr(feature = "specta", specta(type = String))]
        time: NaiveTime,
    },
    Weekdays {
        /// ISO weekdays, Monday = 1 through Sunday = 7.
        days: Vec<u8>,
        #[schemars(with = "String")]
        #[cfg_attr(feature = "specta", specta(type = String))]
        time: NaiveTime,
    },
    Monthly {
        /// Day of the month (1–31). Months without that date are skipped.
        day: u8,
        #[schemars(with = "String")]
        #[cfg_attr(feature = "specta", specta(type = String))]
        time: NaiveTime,
    },
    Interval {
        /// Positive elapsed seconds from the task's creation.
        seconds: u32,
    },
}

impl Recurrence {
    pub(super) fn validate(&self) -> Result<(), &'static str> {
        use chrono::Timelike;

        let time = match self {
            Self::Interval { seconds: 0 } => return Err("Use a positive interval in seconds."),
            Self::Interval { .. } => return Ok(()),
            Self::Weekdays { days, .. }
                if days.is_empty() || days.iter().any(|day| !(1..=7).contains(day)) =>
            {
                return Err("Select weekdays using Monday = 1 through Sunday = 7.");
            }
            Self::Monthly { day, .. } if !(1..=31).contains(day) => {
                return Err("Use a monthly date between 1 and 31.");
            }
            Self::Daily { time } | Self::Weekdays { time, .. } | Self::Monthly { time, .. } => time,
        };
        if time.nanosecond() != 0 {
            return Err("Use a local clock time with whole seconds.");
        }
        Ok(())
    }

    pub(super) fn next_after(
        &self,
        after: DateTime<Utc>,
        zone: Tz,
        anchor: i64,
    ) -> Option<DateTime<Utc>> {
        let time = match self {
            Self::Interval { seconds } => {
                let interval = i64::from(*seconds) * 1000;
                let elapsed = (after.timestamp_millis() - anchor).max(0);
                let steps = elapsed.checked_div(interval)? + 1;
                return DateTime::from_timestamp_millis(anchor + steps * interval);
            }
            Self::Daily { time } | Self::Weekdays { time, .. } | Self::Monthly { time, .. } => time,
        };
        let mut date = after.with_timezone(&zone).date_naive();
        loop {
            let matches = match self {
                Self::Daily { .. } => true,
                Self::Weekdays { days, .. } => {
                    days.contains(&(date.weekday().number_from_monday() as u8))
                }
                Self::Monthly { day, .. } => date.day() == u32::from(*day),
                Self::Interval { .. } => unreachable!("intervals use elapsed time"),
            };
            if matches
                && let Some(local) = zone.from_local_datetime(&date.and_time(*time)).earliest()
                && local > after
            {
                return Some(local.to_utc());
            }
            date = date.succ_opt()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, NaiveTime, Utc};
    use chrono_tz::{America::New_York, UTC};

    use super::Recurrence;

    #[test]
    fn calendar_rules_skip_missing_dates_and_gaps_and_use_first_repeated_time() {
        let daily_gap = Recurrence::Daily {
            time: NaiveTime::from_hms_opt(2, 30, 0).unwrap(),
        };
        let daily_repeat = Recurrence::Daily {
            time: NaiveTime::from_hms_opt(1, 30, 0).unwrap(),
        };
        let monthly = Recurrence::Monthly {
            day: 31,
            time: NaiveTime::from_hms_opt(12, 0, 0).unwrap(),
        };
        for (rule, after, expected) in [
            (&daily_gap, "2026-03-08T00:00:00Z", "2026-03-09T06:30:00Z"),
            (
                &daily_repeat,
                "2026-11-01T00:00:00Z",
                "2026-11-01T05:30:00Z",
            ),
            (
                &daily_repeat,
                "2026-11-01T05:30:00Z",
                "2026-11-02T06:30:00Z",
            ),
            (&monthly, "2026-01-31T17:00:00Z", "2026-03-31T16:00:00Z"),
        ] {
            assert_eq!(
                rule.next_after(after.parse::<DateTime<Utc>>().unwrap(), New_York, 0),
                Some(expected.parse().unwrap()),
                "{rule:?} after {after}",
            );
        }
    }

    #[test]
    fn elapsed_interval_uses_original_creation_anchor() {
        let created: DateTime<Utc> = "2026-01-01T10:15:00.123Z".parse().unwrap();
        let rule = Recurrence::Interval {
            seconds: 6 * 60 * 60,
        };
        for (after, expected) in [
            (created, "2026-01-01T16:15:00.123Z"),
            (
                "2026-01-02T04:16:00Z".parse().unwrap(),
                "2026-01-02T10:15:00.123Z",
            ),
        ] {
            assert_eq!(
                rule.next_after(after, UTC, created.timestamp_millis()),
                Some(expected.parse().unwrap())
            );
        }
    }
}
