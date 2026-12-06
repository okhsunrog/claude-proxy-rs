//! The data the pages render, and where it comes from.
//!
//! The host application implements [`UsageSource`] on top of its database.
//! [`DemoUsage`] is a synthetic source for the demo server and the tests.

use std::{future::Future, pin::Pin};

use serde::Serialize;

/// The time window of a usage chart, with the bucket size it is grouped by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Period {
    Day,
    Week,
    Month,
}

impl Period {
    pub const ALL: [Period; 3] = [Period::Day, Period::Week, Period::Month];

    /// The label used in the UI and by the existing admin API (`24h`, `7d`, `30d`).
    pub fn label(self) -> &'static str {
        match self {
            Period::Day => "24h",
            Period::Week => "7d",
            Period::Month => "30d",
        }
    }

    /// Reads a label sent by the browser. Unknown labels select the default window.
    pub fn parse(label: &str) -> Self {
        Period::ALL
            .into_iter()
            .find(|period| period.label() == label)
            .unwrap_or(Period::Day)
    }

    /// Length of the window in milliseconds.
    pub fn span_ms(self) -> u64 {
        const HOUR: u64 = 3_600_000;
        match self {
            Period::Day => 24 * HOUR,
            Period::Week => 7 * 24 * HOUR,
            Period::Month => 30 * 24 * HOUR,
        }
    }

    /// Size of one bucket in milliseconds: an hour, six hours, or a day.
    pub fn bucket_ms(self) -> u64 {
        const HOUR: u64 = 3_600_000;
        match self {
            Period::Day => HOUR,
            Period::Week => 6 * HOUR,
            Period::Month => 24 * HOUR,
        }
    }
}

/// Usage summed over one time bucket.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsagePoint {
    /// Start of the bucket, in milliseconds since the Unix epoch.
    pub timestamp: u64,
    pub cost_microdollars: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
}

pub type UsageFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<UsagePoint>, String>> + Send + 'a>>;

/// Loads usage history for the pages.
pub trait UsageSource: Send + Sync + 'static {
    /// Returns one point per bucket of `period`, oldest first, with empty
    /// buckets included.
    fn timeseries(&self, period: Period) -> UsageFuture<'_>;
}

/// Synthetic usage with a daily rhythm, the same on every call.
pub struct DemoUsage {
    /// The instant the series ends at, in milliseconds since the Unix epoch.
    pub now_ms: u64,
}

impl Default for DemoUsage {
    fn default() -> Self {
        // 2026-12-06 12:00 UTC
        Self {
            now_ms: 1_796_558_400_000,
        }
    }
}

impl UsageSource for DemoUsage {
    fn timeseries(&self, period: Period) -> UsageFuture<'_> {
        Box::pin(async move {
            let bucket = period.bucket_ms();
            let end = self.now_ms / bucket * bucket;
            let start = self.now_ms.saturating_sub(period.span_ms()) / bucket * bucket;
            Ok((start..=end)
                .step_by(bucket as usize)
                .map(|timestamp| demo_point(timestamp, bucket))
                .collect())
        })
    }
}

fn demo_point(timestamp: u64, bucket_ms: u64) -> UsagePoint {
    // Busy around 14:00 UTC, quiet at night.
    let hour = (timestamp / 3_600_000 % 24) as f64;
    let rhythm = 0.55 + 0.45 * ((hour - 14.0) / 24.0 * std::f64::consts::TAU).cos();
    let noise = 0.6 + 0.8 * unit_noise(timestamp);
    let hours = (bucket_ms / 3_600_000) as f64;
    let volume = rhythm * noise * hours;

    let scaled = |per_hour: f64, salt: u64| {
        (per_hour * volume * (0.8 + 0.4 * unit_noise(timestamp ^ salt))) as u64
    };
    let input_tokens = scaled(42_000.0, 1);
    let output_tokens = scaled(18_000.0, 2);
    let cache_read_tokens = scaled(310_000.0, 3);
    let cache_write_tokens = scaled(36_000.0, 4);
    // Sonnet-class prices in dollars per million tokens equal microdollars per token.
    let cost_microdollars = (input_tokens as f64 * 3.0
        + output_tokens as f64 * 15.0
        + cache_read_tokens as f64 * 0.3
        + cache_write_tokens as f64 * 3.75) as u64;

    UsagePoint {
        timestamp,
        cost_microdollars,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
    }
}

/// A repeatable value in `0.0..1.0` for a seed (SplitMix64).
fn unit_noise(seed: u64) -> f64 {
    let mut z = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    (z >> 11) as f64 / (1u64 << 53) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_period_labels_select_the_default() {
        assert_eq!(Period::parse("7d"), Period::Week);
        assert_eq!(Period::parse("1y"), Period::Day);
    }

    #[test]
    fn demo_series_covers_the_whole_period() {
        let source = DemoUsage::default();
        for (period, buckets) in [(Period::Day, 25), (Period::Week, 29), (Period::Month, 31)] {
            let points = block_on(source.timeseries(period)).unwrap();
            assert_eq!(points.len(), buckets, "{period:?}");
            assert!(
                points
                    .windows(2)
                    .all(|pair| { pair[1].timestamp - pair[0].timestamp == period.bucket_ms() })
            );
        }
    }

    fn block_on<T>(future: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(future)
    }
}
