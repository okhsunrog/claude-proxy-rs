//! Number and time formatting shared by both chart variants.
//!
//! `assets/usage-chart.js` repeats the number formats for Chart.js, whose
//! tick and tooltip callbacks run in the browser.

use chrono::DateTime;

use crate::chart::TimeFormat;

/// Formats a cost for an axis tick or tooltip, with more digits for small amounts.
pub fn dollars(value: f64) -> String {
    if value >= 1.0 {
        format!("${value:.1}")
    } else if value >= 0.01 {
        format!("${value:.2}")
    } else {
        format!("${value:.3}")
    }
}

/// Formats a token count for an axis tick or tooltip, such as `310K` or `1.8M`.
pub fn token_count(value: f64) -> String {
    if value >= 1_000_000.0 {
        format!("{:.1}M", value / 1_000_000.0)
    } else if value >= 1_000.0 {
        format!("{:.0}K", value / 1_000.0)
    } else {
        format!("{value:.0}")
    }
}

/// Formats a total token count with one more digit than [`token_count`].
pub fn token_total(value: u64) -> String {
    let value = value as f64;
    if value >= 1_000_000.0 {
        format!("{:.2}M", value / 1_000_000.0)
    } else if value >= 1_000.0 {
        format!("{:.1}K", value / 1_000.0)
    } else {
        format!("{value:.0}")
    }
}

/// Writes a timestamp in UTC. The server does not know the viewer's time
/// zone, so this is the text shown until `<local-time>` replaces it.
pub fn utc_label(timestamp_ms: u64, format: TimeFormat) -> String {
    let Some(time) = i64::try_from(timestamp_ms)
        .ok()
        .and_then(DateTime::from_timestamp_millis)
    else {
        return String::new();
    };
    match format {
        TimeFormat::Time => time.format("%H:%M UTC").to_string(),
        TimeFormat::Date => time.format("%b %-d").to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_costs_keep_their_significant_digits() {
        assert_eq!(dollars(12.345), "$12.3");
        assert_eq!(dollars(0.5), "$0.50");
        assert_eq!(dollars(0.004), "$0.004");
    }

    #[test]
    fn token_counts_are_abbreviated() {
        assert_eq!(token_count(950.0), "950");
        assert_eq!(token_count(310_400.0), "310K");
        assert_eq!(token_count(1_840_000.0), "1.8M");
        assert_eq!(token_total(1_843_000), "1.84M");
    }

    #[test]
    fn labels_are_written_in_utc() {
        // 2026-12-06 12:00 UTC
        let noon = 1_796_558_400_000;
        assert_eq!(utc_label(noon, TimeFormat::Time), "12:00 UTC");
        assert_eq!(utc_label(noon, TimeFormat::Date), "Dec 6");
    }
}
