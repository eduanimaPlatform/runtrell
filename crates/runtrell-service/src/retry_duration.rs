// SPDX-License-Identifier: Apache-2.0
use serde::{Deserialize, Deserializer, Serialize, Serializer, de, ser};

/// A `google.protobuf.Duration` in an execution service response.
#[derive(Clone, Copy, PartialEq, Eq, Hash, prost::Message)]
pub struct RetryDuration {
    #[prost(int64, tag = "1")]
    pub seconds: i64,
    #[prost(int32, tag = "2")]
    pub nanos: i32,
}

const MAX_SECONDS: i64 = 315_576_000_000;

impl RetryDuration {
    fn parse(text: &str) -> Option<Self> {
        let text = text.strip_suffix('s')?;
        let (sign, digits) = text
            .strip_prefix('-')
            .map_or((1, text), |digits| (-1, digits));
        let (seconds, nanos) = match digits.split_once('.') {
            Some((seconds, fractional)) if (1..=9).contains(&fractional.len()) => {
                let fractional_digits = fractional.len() as u32;
                if !fractional.bytes().all(|digit| digit.is_ascii_digit()) {
                    return None;
                }
                (
                    seconds,
                    fractional.parse::<i32>().ok()? * 10_i32.pow(9 - fractional_digits),
                )
            }
            Some(_) => return None,
            None => (digits, 0),
        };
        if !seconds.bytes().all(|digit| digit.is_ascii_digit()) {
            return None;
        }
        let seconds = seconds.parse::<i64>().ok()?;
        (seconds <= MAX_SECONDS).then_some(Self {
            seconds: i64::from(sign) * seconds,
            nanos: sign * nanos,
        })
    }
}

impl Serialize for RetryDuration {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let seconds = self.seconds.unsigned_abs();
        let nanos = self.nanos.unsigned_abs();
        if seconds > MAX_SECONDS as u64
            || nanos >= 1_000_000_000
            || (self.seconds > 0 && self.nanos < 0)
            || (self.seconds < 0 && self.nanos > 0)
        {
            return Err(ser::Error::custom("invalid protobuf duration"));
        }
        let sign = if self.seconds < 0 || self.nanos < 0 {
            "-"
        } else {
            ""
        };
        if nanos == 0 {
            return serializer.collect_str(&format_args!("{sign}{seconds}s"));
        }
        let (fraction, width) = if nanos.is_multiple_of(1_000_000) {
            (nanos / 1_000_000, 3)
        } else if nanos.is_multiple_of(1_000) {
            (nanos / 1_000, 6)
        } else {
            (nanos, 9)
        };
        serializer.collect_str(&format_args!("{sign}{seconds}.{fraction:0width$}s"))
    }
}

impl<'de> Deserialize<'de> for RetryDuration {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).ok_or_else(|| de::Error::custom("invalid protobuf duration"))
    }
}
