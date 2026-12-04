use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Accepts either Unix epoch seconds (integer/numeric string) or ISO-8601 date/datetime strings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum TimeInput {
    Seconds(i64),
    Text(String),
}

impl TimeInput {
    /// Parse to Unix epoch seconds.
    pub fn to_unix_seconds(&self) -> Result<i64, String> {
        match self {
            Self::Seconds(s) => Ok(*s),
            Self::Text(raw) => parse_time_str_to_seconds(raw),
        }
    }

    /// Convert to Unix epoch milliseconds (used by `douyin-open-cli video list`).
    pub fn to_millis(&self) -> Result<i64, String> {
        self.to_unix_seconds()?
            .checked_mul(1_000)
            .ok_or_else(|| "timestamp overflow converting seconds to milliseconds".to_string())
    }

    /// Convert to Unix epoch microseconds (used by `douyin-open-cli user favorites`).
    pub fn to_micros(&self) -> Result<i64, String> {
        self.to_unix_seconds()?
            .checked_mul(1_000_000)
            .ok_or_else(|| "timestamp overflow converting seconds to microseconds".to_string())
    }
}

fn parse_time_str_to_seconds(raw: &str) -> Result<i64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("timestamp string must not be empty".to_string());
    }
    if let Ok(secs) = trimmed.parse::<i64>() {
        return Ok(secs);
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(dt.with_timezone(&Utc).timestamp());
    }
    for fmt in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, fmt) {
            return Ok(naive.and_utc().timestamp());
        }
    }
    if let Ok(date) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        let naive = date
            .and_hms_opt(0, 0, 0)
            .ok_or_else(|| format!("invalid date '{trimmed}'"))?;
        return Ok(naive.and_utc().timestamp());
    }
    Err(format!(
        "unsupported timestamp '{trimmed}'; expected ISO-8601 (e.g. 2026-01-15T00:00:00Z) or Unix seconds"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_iso8601_and_unix_seconds_to_millis_and_micros() {
        let iso = TimeInput::Text("2026-01-01T00:00:00Z".to_string());
        let expected_secs = 1_767_225_600_i64;
        assert_eq!(iso.to_unix_seconds().unwrap(), expected_secs);
        assert_eq!(iso.to_millis().unwrap(), expected_secs * 1_000);
        assert_eq!(iso.to_micros().unwrap(), expected_secs * 1_000_000);

        let unix = TimeInput::Seconds(1_767_225_600);
        assert_eq!(unix.to_millis().unwrap(), expected_secs * 1_000);
        assert_eq!(unix.to_micros().unwrap(), expected_secs * 1_000_000);
    }
}
