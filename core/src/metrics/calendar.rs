//! UTC ordinals for calendar and epoch-aligned fixed intervals.
use super::{Deserialize, Error, Result, Serialize, Value, json};
use time::{Date, Month, OffsetDateTime};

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

    pub(super) fn ordinal(self, value: tantivy::DateTime) -> i64 {
        // Truncation toward zero would put the last nanosecond of 1969 in 1970.
        let millis = value.into_timestamp_nanos().div_euclid(1_000_000);
        match self {
            Self::FixedMillis(width) => millis.div_euclid(width),
            // 1970-01-01 was a Thursday. Week 0 starts Monday, 1969-12-29.
            Self::Week => (millis + 3 * DAY).div_euclid(7 * DAY),
            _ => {
                let utc = value.into_utc();
                let months = i64::from(utc.year()) * 12 + i64::from(utc.month() as u8) - 1;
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

    pub(super) fn bucket(self, bin: i64, count: u64) -> Result<Value> {
        let invalid = || Error::Invalid("date histogram key out of range".into());
        let start = match self {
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
        let utc = OffsetDateTime::from_unix_timestamp_nanos(i128::from(start) * 1_000_000)
            .map_err(|_| invalid())?;
        if utc.year() < 1 {
            return Err(invalid());
        }
        let label = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
            utc.year(),
            utc.month() as u8,
            utc.day(),
            utc.hour(),
            utc.minute(),
            utc.second(),
            utc.millisecond()
        );
        Ok(json!({"key":start,"key_as_string":label,"doc_count":count}))
    }
}
