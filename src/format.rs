// ============================================================================
// Module:       format
// Description:  Human-sized numbers and durations: token counts, ages,
//               dollars, window lengths, and text that must fit a column.
//
// Dependencies: std only
// ============================================================================

//! Formatting shared by the TUI and the plain-text report.
//!
//! Everything here is a pure function of its input so the column widths in
//! the UI can be reasoned about: [`tokens`] never exceeds seven characters
//! for any `u64` below a trillion, and [`age`] never exceeds six.

use std::time::Duration;

/// Accepts a bare number of seconds or a suffixed one: `300`, `90s`, `5m`, `1h`, `2d`.
///
/// # Errors
///
/// Returns a message suitable for clap when the text is empty, not a
/// number, or not positive.
pub(crate) fn parse_duration(input: &str) -> Result<Duration, String> {
    let text = input.trim().to_ascii_lowercase();
    let (digits, multiplier) = if let Some(rest) = text.strip_suffix('s') {
        (rest, 1.0)
    } else if let Some(rest) = text.strip_suffix('m') {
        (rest, 60.0)
    } else if let Some(rest) = text.strip_suffix('h') {
        (rest, 3600.0)
    } else if let Some(rest) = text.strip_suffix('d') {
        (rest, 86_400.0)
    } else {
        (text.as_str(), 1.0)
    };
    if digits.is_empty() {
        return Err(format!("invalid duration `{input}` (try 300, 5m, 1h)"));
    }
    let value: f64 = digits
        .parse()
        .map_err(|_| format!("invalid duration `{input}` (try 300, 5m, 1h)"))?;
    if !value.is_finite() || value <= 0.0 {
        return Err(format!("duration must be positive: `{input}`"));
    }
    Ok(Duration::from_secs_f64(value * multiplier))
}

/// A window length the way a person would say it: `5m`, `1h`, `90s`.
pub(crate) fn window(window: Duration) -> String {
    let secs = window.as_secs();
    if secs > 0 && secs.is_multiple_of(3600) {
        format!("{}h", secs / 3600)
    } else if secs > 0 && secs.is_multiple_of(60) {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

/// Compact token counts: `842`, `1.5k`, `12.3k`, `1.24M`, `2.10B`.
pub(crate) fn tokens(count: u64) -> String {
    let value = count as f64;
    if value >= 1e9 {
        format!("{:.2}B", value / 1e9)
    } else if value >= 1e6 {
        format!("{:.2}M", value / 1e6)
    } else if value >= 1e3 {
        format!("{:.1}k", value / 1e3)
    } else {
        count.to_string()
    }
}

/// [`tokens`] for a fractional rate or a weighted total.
pub(crate) fn load(value: f64) -> String {
    tokens(value.max(0.0).round() as u64)
}

/// Dollars at a precision that suits the size: `$0.004`, `$1.23`, `$1.2k`.
pub(crate) fn dollars(value: f64) -> String {
    let value = value.max(0.0);
    if value >= 10_000.0 {
        format!("${:.1}k", value / 1_000.0)
    } else if value >= 100.0 {
        format!("${value:.0}")
    } else if value >= 0.995 || value == 0.0 {
        format!("${value:.2}")
    } else {
        format!("${value:.3}")
    }
}

/// How long ago, in the largest two units that matter: `4s`, `3m07s`, `2h15m`, `5d`.
pub(crate) fn age(secs: i64) -> String {
    let secs = secs.max(0);
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m{:02}s", secs / 60, secs % 60)
    } else if secs < 86_400 {
        format!("{}h{:02}m", secs / 3600, (secs % 3600) / 60)
    } else {
        format!("{}d", secs / 86_400)
    }
}

/// Cuts `text` to `max` characters, marking the cut with an ellipsis.
pub(crate) fn truncate(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Keeps the end of `text`, which is the part of a path that identifies it.
pub(crate) fn tail(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if max == 0 || count <= max {
        return text.to_owned();
    }
    let mut out = String::from("…");
    out.extend(text.chars().skip(count - (max - 1)));
    out
}

/// Collapses runs of whitespace (newlines included) into single spaces.
pub(crate) fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::{age, dollars, one_line, parse_duration, tail, tokens, truncate, window};
    use std::time::Duration;

    #[test]
    fn durations_parse_with_and_without_suffixes() -> anyhow::Result<()> {
        let parse = |text| parse_duration(text).map_err(anyhow::Error::msg);
        assert_eq!(parse("300")?, Duration::from_secs(300), "bare seconds");
        assert_eq!(parse("5m")?, Duration::from_secs(300), "minutes");
        assert_eq!(parse("90s")?, Duration::from_secs(90), "seconds");
        assert_eq!(parse("1h")?, Duration::from_secs(3600), "hours");
        assert_eq!(parse("1d")?, Duration::from_secs(86_400), "days");
        assert!(parse_duration("nope").is_err(), "words are refused");
        assert!(parse_duration("0").is_err(), "zero is refused");
        assert!(parse_duration("m").is_err(), "a bare suffix is refused");
        Ok(())
    }

    #[test]
    fn windows_print_in_their_largest_unit() -> anyhow::Result<()> {
        assert_eq!(window(Duration::from_secs(300)), "5m", "minutes");
        assert_eq!(window(Duration::from_secs(7200)), "2h", "hours");
        assert_eq!(window(Duration::from_secs(45)), "45s", "seconds");
        Ok(())
    }

    #[test]
    fn token_counts_stay_compact() -> anyhow::Result<()> {
        assert_eq!(tokens(0), "0", "zero");
        assert_eq!(tokens(999), "999", "below a thousand");
        assert_eq!(tokens(1_500), "1.5k", "thousands");
        assert_eq!(tokens(1_234_567), "1.23M", "millions");
        assert_eq!(tokens(2_100_000_000), "2.10B", "billions");
        Ok(())
    }

    #[test]
    fn dollars_pick_a_sensible_precision() -> anyhow::Result<()> {
        assert_eq!(dollars(0.0), "$0.00", "zero");
        assert_eq!(dollars(0.0042), "$0.004", "fractions of a cent");
        assert_eq!(dollars(12.345), "$12.35", "ordinary amounts");
        assert_eq!(dollars(432.1), "$432", "hundreds drop the cents");
        assert_eq!(dollars(12_345.0), "$12.3k", "thousands abbreviate");
        Ok(())
    }

    #[test]
    fn ages_and_cuts_fit_their_columns() -> anyhow::Result<()> {
        assert_eq!(age(4), "4s", "seconds");
        assert_eq!(age(187), "3m07s", "minutes");
        assert_eq!(age(8_100), "2h15m", "hours");
        assert_eq!(age(500_000), "5d", "days");
        assert_eq!(truncate("abcdef", 4), "abc…", "truncate keeps the start");
        assert_eq!(tail("abcdef", 4), "…def", "tail keeps the end");
        assert_eq!(one_line(" a\n b\t c "), "a b c", "whitespace collapses");
        Ok(())
    }
}
