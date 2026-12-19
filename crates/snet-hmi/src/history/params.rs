//! Query-string helpers shared by the history endpoints.

use crate::core::ApiError;
use chrono::{DateTime, SecondsFormat, Utc};

/// The decoded `?a=1&b=2` pairs of a request (later duplicates win in [`Params::get`]).
pub(super) struct Params(pub Vec<(String, String)>);

impl Params {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.trim())
            .filter(|value| !value.is_empty())
    }

    /// Every value of `name`, with comma-separated lists flattened (`tags=A,B&tags=C`).
    pub fn list(&self, name: &str) -> Vec<String> {
        self.0
            .iter()
            .filter(|(key, _)| key == name)
            .flat_map(|(_, value)| value.split(','))
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_owned)
            .collect()
    }
}

/// Unix seconds, or an RFC 3339 time. (A `+` in an offset arrives as a space after URL
/// decoding, so one retry restores it.)
pub(super) fn parse_time(name: &str, text: &str) -> Result<i64, ApiError> {
    let text = text.trim();
    if let Ok(seconds) = text.parse::<i64>() {
        if seconds.unsigned_abs() > 100_000_000_000 {
            return Err(ApiError::bad_request(format!(
                "{name}={text} looks like milliseconds; times are Unix seconds or RFC 3339"
            )));
        }
        return Ok(seconds);
    }
    if let Ok(seconds) = text.parse::<f64>() {
        if seconds.is_finite() && seconds.abs() < 1e11 {
            return Ok(seconds.floor() as i64);
        }
    }
    DateTime::parse_from_rfc3339(text)
        .or_else(|_| DateTime::parse_from_rfc3339(&text.replace(' ', "+")))
        .map(|time| time.timestamp())
        .map_err(|_| {
            ApiError::bad_request(format!(
                "{name}={text:?} is not a time (Unix seconds or RFC 3339)"
            ))
        })
}

/// `2026-11-11T12:06:43Z`
pub(super) fn rfc3339(unix: i64) -> String {
    rfc3339_nanos(unix, 0, false)
}

/// RFC 3339 UTC, with milliseconds when `millis` is set.
pub(super) fn rfc3339_nanos(unix: i64, nanos: u32, millis: bool) -> String {
    DateTime::<Utc>::from_timestamp(unix, nanos)
        .map(|time| {
            time.to_rfc3339_opts(
                if millis {
                    SecondsFormat::Millis
                } else {
                    SecondsFormat::Secs
                },
                true,
            )
        })
        .unwrap_or_else(|| unix.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_unix_rfc3339_and_plus_offsets() {
        assert_eq!(parse_time("from", "1794398803").unwrap(), 1_794_398_803);
        assert_eq!(parse_time("from", "1794398803.9").unwrap(), 1_794_398_803);
        assert_eq!(
            parse_time("from", "2026-11-11T12:06:43Z").unwrap(),
            1_794_398_803
        );
        // "+08:00" after form decoding has become " 08:00".
        assert_eq!(
            parse_time("from", "2026-11-11T20:06:43 08:00").unwrap(),
            1_794_398_803
        );
        assert!(parse_time("from", "yesterday").is_err());
        assert!(parse_time("from", "1794398803000").is_err());
    }

    #[test]
    fn params_take_last_value_and_split_lists() {
        let params = Params(vec![
            ("tags".into(), "A, B".into()),
            ("tags".into(), "C".into()),
            ("step".into(), "1".into()),
            ("step".into(), "5".into()),
            ("empty".into(), " ".into()),
        ]);
        assert_eq!(params.list("tags"), vec!["A", "B", "C"]);
        assert_eq!(params.get("step"), Some("5"));
        assert_eq!(params.get("empty"), None);
        assert_eq!(rfc3339(1_794_398_803), "2026-11-11T12:06:43Z");
        assert_eq!(
            rfc3339_nanos(1_794_398_803, 878_000_000, true),
            "2026-11-11T12:06:43.878Z"
        );
    }
}
