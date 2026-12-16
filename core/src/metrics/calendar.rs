//! Calendar and epoch-aligned fixed intervals in local wall time.
use super::{Deserialize, Error, Result, Serialize, Value, json};
use std::fmt::Write;
use time::{Date, Month, OffsetDateTime, UtcOffset};

const DAY: i64 = 86_400_000;

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DateInterval {
    FixedMillis(i64),
    Week,
    Month,
    Quarter,
    Year,
}

impl DateInterval {
    pub(super) fn validate(self) -> Result<()> {
        if let Self::FixedMillis(ms) = self
            && !(1..=DAY * 1_000_000).contains(&ms)
        {
            return Err(Error::Invalid("invalid date histogram interval".into()));
        }
        Ok(())
    }

    pub(super) fn ordinal(self, value: tantivy::DateTime, offset: UtcOffset) -> i64 {
        // Truncation toward zero would put the last nanosecond of 1969 in 1970.
        // Apply the offset after reducing to milliseconds. Adding it to
        // the original nanoseconds can overflow near either storage limit.
        let millis = value.into_timestamp_nanos().div_euclid(1_000_000)
            + i64::from(offset.whole_seconds()) * 1000;
        match self {
            Self::FixedMillis(width) => millis.div_euclid(width),
            // 1970-01-01 was a Thursday. Week 0 starts Monday, 1969-12-29.
            Self::Week => (millis + 3 * DAY).div_euclid(7 * DAY),
            _ => {
                let local = value.into_utc().to_offset(offset);
                let months = i64::from(local.year()) * 12 + i64::from(local.month() as u8) - 1;
                months / self.months()
            }
        }
    }

    fn months(self) -> i64 {
        match self {
            Self::Quarter => 3,
            Self::Year => 12,
            _ => 1,
        }
    }

    pub(super) fn bucket(self, bin: i64, count: u64, offset: UtcOffset) -> Result<Value> {
        let invalid = || Error::Invalid("date histogram key out of range".into());
        let local_start = match self {
            Self::FixedMillis(width) => bin.checked_mul(width).ok_or_else(invalid)?,
            Self::Week => bin * 7 * DAY - 3 * DAY,
            _ => {
                let months = bin * self.months();
                let month = Month::try_from((months % 12 + 1) as u8).map_err(|_| invalid())?;
                Date::from_calendar_date((months / 12) as i32, month, 1)
                    .map_err(|_| invalid())?
                    .midnight()
                    .assume_utc()
                    .unix_timestamp()
                    * 1000
            }
        };
        let start = local_start
            .checked_sub(i64::from(offset.whole_seconds()) * 1000)
            .ok_or_else(invalid)?;
        let utc = OffsetDateTime::from_unix_timestamp_nanos(i128::from(start) * 1_000_000)
            .map_err(|_| invalid())?;
        let local = utc.to_offset(offset);
        if utc.year() < 1 || local.year() < 1 {
            return Err(invalid());
        }
        let mut label = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}",
            local.year(),
            local.month() as u8,
            local.day(),
            local.hour(),
            local.minute(),
            local.second(),
            local.millisecond()
        );
        if offset.is_utc() {
            label.push('Z');
        } else {
            let minutes = offset.whole_minutes().unsigned_abs();
            let sign = if offset.is_negative() { '-' } else { '+' };
            write!(label, "{sign}{:02}:{:02}", minutes / 60, minutes % 60)
                .map_err(|_| invalid())?;
        }
        Ok(json!({"key":start,"key_as_string":label,"doc_count":count}))
    }
}

/// Exact IANA names with unambiguous midnights in the supported date range.
#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
pub enum DayZone {
    #[serde(rename = "Europe/Amsterdam")]
    Amsterdam,
    #[serde(rename = "Europe/Brussels")]
    Brussels,
    #[serde(rename = "Europe/Berlin")]
    Berlin,
    #[serde(rename = "Europe/London")]
    London,
    #[serde(rename = "America/New_York")]
    NewYork,
}

impl DayZone {
    pub(super) fn load(self) -> Result<jiff::tz::TimeZone> {
        let name = match self {
            Self::Amsterdam => "Europe/Amsterdam",
            Self::Brussels => "Europe/Brussels",
            Self::Berlin => "Europe/Berlin",
            Self::London => "Europe/London",
            Self::NewYork => "America/New_York",
        };
        jiff::tz::TimeZoneDatabase::bundled()
            .get(name)
            .map_err(|_| Error::Invalid("unavailable bundled time zone".into()))
    }
}

fn invalid_day() -> Error {
    Error::Invalid("named zones require unique local midnights in 1970 through 2099".into())
}

pub(super) fn local_day(zone: &jiff::tz::TimeZone, value: tantivy::DateTime) -> Result<i64> {
    let ms = value.into_timestamp_nanos().div_euclid(1_000_000);
    let instant = jiff::Timestamp::from_millisecond(ms).map_err(|_| invalid_day())?;
    let local_ms = ms + i64::from(zone.to_offset(instant).seconds()) * 1_000;
    // 2100-01-01 00:00 local time, exclusive.
    if !(0..4_102_444_800_000).contains(&local_ms) {
        return Err(invalid_day());
    }
    Ok(local_ms.div_euclid(DAY))
}

pub(super) fn day_bucket(zone: &jiff::tz::TimeZone, bin: i64, count: u64) -> Result<Value> {
    // Each bin denotes a civil date. Resolve its own midnight independently
    // because tomorrow can be 23 or 25 elapsed hours away.
    let wall = jiff::Timestamp::from_millisecond(bin * DAY).map_err(|_| invalid_day())?;
    let midnight = jiff::tz::TimeZone::UTC.to_datetime(wall);
    let instant = zone
        .to_ambiguous_timestamp(midnight)
        .unambiguous()
        .map_err(|_| invalid_day())?;
    let offset = UtcOffset::from_whole_seconds(zone.to_offset(instant).seconds())
        .map_err(|_| invalid_day())?;
    DateInterval::FixedMillis(DAY).bucket(bin, count, offset)
}

#[test]
#[ignore = "check the entire supported calendar when updating the timezone database"]
fn every_named_midnight_round_trips() {
    use tantivy::DateTime;
    for name in [
        DayZone::Amsterdam,
        DayZone::Brussels,
        DayZone::Berlin,
        DayZone::London,
        DayZone::NewYork,
    ] {
        let zone = name.load().unwrap();
        for day in 0..47_482 {
            let key = day_bucket(&zone, day, 0).unwrap()["key"].as_i64().unwrap();
            let at = |ms| local_day(&zone, DateTime::from_timestamp_millis(ms));
            assert_eq!(at(key).unwrap(), day);
            if day == 0 {
                assert!(at(key - 1).is_err());
            } else {
                assert_eq!(at(key - 1).unwrap(), day - 1);
            }
        }
        let end = day_bucket(&zone, 47_482, 0).unwrap()["key"]
            .as_i64()
            .unwrap();
        assert!(local_day(&zone, DateTime::from_timestamp_millis(end)).is_err());
    }
}
