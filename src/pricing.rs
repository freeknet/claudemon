// ============================================================================
// Module:       pricing
// Description:  What a token costs: the model-neutral load weights, per-model
//               list prices, and each model's context window.
//
// Dependencies: std only
// ============================================================================

//! Two different ways of putting a size on token usage.
//!
//! **Load** is model-neutral: input 1x, cache-write 1.25x, cache-read 0.1x,
//! output 5x. Those ratios make a cache-heavy agent session and an
//! output-heavy one comparable on one scale, and the budget is expressed in
//! it. It deliberately does not change when a model's price does, so a
//! budget set last month still means the same thing.
//!
//! **Cost** is an estimate in dollars from list prices, computed per
//! request when it is read (see `store::transcript`). Prices come from
//! [`price_for`], matched on the model id. Cache writes are charged at 1.25x
//! input for the 5-minute TTL and 2x for the 1-hour TTL, and fast mode at
//! twice the standard rate. Subscription plans are not billed per token, so
//! for them the figure is what the same work would cost on the API.

/// Load weight of an uncached input token.
pub(crate) const WEIGHT_INPUT: f64 = 1.0;
/// Load weight of a token written to the prompt cache.
pub(crate) const WEIGHT_CACHE_WRITE: f64 = 1.25;
/// Load weight of a token read back from the prompt cache.
pub(crate) const WEIGHT_CACHE_READ: f64 = 0.1;
/// Load weight of an output token.
pub(crate) const WEIGHT_OUTPUT: f64 = 5.0;

/// Cost-weighted "load" for a mix of token kinds.
pub(crate) fn weighted(input: u64, cache_write: u64, cache_read: u64, output: u64) -> f64 {
    input as f64 * WEIGHT_INPUT
        + cache_write as f64 * WEIGHT_CACHE_WRITE
        + cache_read as f64 * WEIGHT_CACHE_READ
        + output as f64 * WEIGHT_OUTPUT
}

/// List prices for one model, in dollars per million tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Price {
    /// Uncached input.
    pub(crate) input: f64,
    /// Output, thinking included.
    pub(crate) output: f64,
    /// Prompt-cache reads.
    pub(crate) cache_read: f64,
}

impl Price {
    /// A price whose cache reads are a tenth of input, the long-standing ratio.
    const fn classic(input: f64, output: f64) -> Self {
        Self {
            input,
            output,
            cache_read: input / 10.0,
        }
    }

    /// Writes to the 5-minute cache.
    pub(crate) fn cache_write_5m(self) -> f64 {
        self.input * 1.25
    }

    /// Writes to the 1-hour cache, which Claude Code uses by default.
    pub(crate) fn cache_write_1h(self) -> f64 {
        self.input * 2.0
    }
}

/// Model-id fragments and their prices, most specific first: the first
/// fragment the id contains wins, so `opus-5-5` must precede `opus-5`.
const PRICES: &[(&str, Price)] = &[
    (
        "fable-5-2",
        Price {
            input: 8.0,
            output: 40.0,
            cache_read: 0.20,
        },
    ),
    (
        "mythos-5-2",
        Price {
            input: 8.0,
            output: 40.0,
            cache_read: 0.20,
        },
    ),
    ("fable-5", Price::classic(10.0, 50.0)),
    ("mythos-5", Price::classic(10.0, 50.0)),
    (
        "opus-5-5",
        Price {
            input: 4.0,
            output: 20.0,
            cache_read: 0.20,
        },
    ),
    ("opus-5", Price::classic(5.0, 25.0)),
    ("opus-4-8", Price::classic(5.0, 25.0)),
    ("opus-4-7", Price::classic(5.0, 25.0)),
    ("opus-4-6", Price::classic(5.0, 25.0)),
    ("opus-4-5", Price::classic(5.0, 25.0)),
    ("opus-4", Price::classic(15.0, 75.0)),
    ("opus-3", Price::classic(15.0, 75.0)),
    (
        "sonnet-5-5",
        Price {
            input: 2.0,
            output: 10.0,
            cache_read: 0.10,
        },
    ),
    ("sonnet-5", Price::classic(2.0, 10.0)),
    ("sonnet-4", Price::classic(3.0, 15.0)),
    ("sonnet-3", Price::classic(3.0, 15.0)),
    ("haiku-5-5", Price::classic(0.10, 0.50)),
    ("haiku-4-5", Price::classic(1.0, 5.0)),
    ("haiku-3-5", Price::classic(0.80, 4.0)),
    ("haiku-3", Price::classic(0.25, 1.25)),
];

/// Bare aliases Claude Code accepts (`--model opus`), resolved to the
/// current model in that family.
const ALIASES: &[(&str, &str)] = &[
    ("fable", "fable-5-2"),
    ("mythos", "mythos-5-2"),
    ("opus", "opus-5-5"),
    ("sonnet", "sonnet-5-5"),
    ("haiku", "haiku-5-5"),
];

/// The list price for `model`, or `None` for models this build does not
/// know (and for Claude Code's `<synthetic>` placeholder turns).
pub(crate) fn price_for(model: &str) -> Option<Price> {
    let model = canonical(model);
    PRICES
        .iter()
        .find(|(fragment, _)| model.contains(fragment))
        .map(|(_, price)| *price)
}

/// The context window of `model`, in tokens.
///
/// Every model from the 4.6 generation on has 1M by default; earlier ones
/// have 200K unless Claude Code asked for the 1M beta (its `[1m]` suffix).
pub(crate) fn context_window(model: &str) -> u64 {
    const MILLION: &[&str] = &[
        "fable", "mythos", "opus-5", "sonnet-5", "haiku-5", "-4-6", "-4-7", "-4-8", "[1m]",
    ];
    let model = canonical(model);
    if MILLION.iter().any(|fragment| model.contains(fragment)) {
        1_000_000
    } else {
        200_000
    }
}

/// A short, family-and-version name for tables: `opus 5.5`, `sonnet 4.6`.
pub(crate) fn short_name(model: &str) -> String {
    let model = canonical(model);
    let trimmed = model.strip_prefix("claude-").unwrap_or(&model);
    let mut parts = trimmed.split('-');
    let Some(family) = parts.next() else {
        return model.clone();
    };
    // Dated snapshots end in an 8-digit date; the version is what precedes it.
    let version: Vec<&str> = parts
        .take_while(|part| part.len() <= 2 && part.chars().all(|c| c.is_ascii_digit()))
        .collect();
    if version.is_empty() {
        family.to_owned()
    } else {
        format!("{family} {}", version.join("."))
    }
}

/// Lowercased, with a bare alias expanded to its current model.
fn canonical(model: &str) -> String {
    let model = model.trim().to_ascii_lowercase();
    ALIASES
        .iter()
        .find(|(alias, _)| model == *alias)
        .map_or(model.clone(), |(_, full)| format!("claude-{full}"))
}

#[cfg(test)]
mod tests {
    use super::{context_window, price_for, short_name, weighted};

    #[test]
    fn load_weights_cache_reads_below_output() -> anyhow::Result<()> {
        assert!(
            (weighted(0, 0, 1_000_000, 0) - 100_000.0).abs() < 1e-6,
            "a cache read is a tenth of an input token"
        );
        assert!(
            (weighted(0, 0, 0, 200_000) - 1_000_000.0).abs() < 1e-6,
            "an output token is five input tokens"
        );
        Ok(())
    }

    #[test]
    fn prices_match_the_most_specific_fragment() -> anyhow::Result<()> {
        let input = |model| price_for(model).map(|price| price.input);
        assert_eq!(input("claude-opus-5-5"), Some(4.0), "opus 5.5");
        assert_eq!(input("claude-opus-5"), Some(5.0), "opus 5 is not opus 5.5");
        assert_eq!(input("claude-opus-4-1-20250805"), Some(15.0), "opus 4.1");
        assert_eq!(input("claude-sonnet-5-5"), Some(2.0), "sonnet 5.5");
        assert_eq!(input("claude-haiku-4-5"), Some(1.0), "haiku 4.5");
        assert_eq!(
            input("fable"),
            Some(8.0),
            "a bare alias is the current model"
        );
        assert_eq!(input("<synthetic>"), None, "placeholders are unpriced");
        Ok(())
    }

    #[test]
    fn context_windows_follow_the_generation() -> anyhow::Result<()> {
        assert_eq!(context_window("claude-opus-5-5"), 1_000_000, "5.x has 1M");
        assert_eq!(context_window("claude-sonnet-4-6"), 1_000_000, "4.6 has 1M");
        assert_eq!(
            context_window("claude-haiku-4-5"),
            200_000,
            "haiku 4.5 has 200K"
        );
        assert_eq!(
            context_window("claude-sonnet-4-5[1m]"),
            1_000_000,
            "the 1M beta suffix counts"
        );
        Ok(())
    }

    #[test]
    fn short_names_drop_the_vendor_and_the_date() -> anyhow::Result<()> {
        assert_eq!(
            short_name("claude-opus-5-5"),
            "opus 5.5",
            "two-part version"
        );
        assert_eq!(short_name("claude-opus-4-1-20250805"), "opus 4.1", "dated");
        assert_eq!(short_name("claude-fable-5"), "fable 5", "one-part version");
        assert_eq!(short_name("sonnet"), "sonnet 5.5", "alias");
        Ok(())
    }
}
