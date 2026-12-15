//! Estimated quota cost of an attempt, by model and service tier.
//!
//! The estimate only splits a rise of the weekly percentage between keys that
//! used the account in the same span, so only the ratios between entries
//! matter. A span with a single key never consults it.
//!
//! The values live in `key-quota-weights.json` in this directory, which is
//! compiled in. A file of the same name ([`FILE_NAME`]) beside the database
//! replaces it without a rebuild. It is read on every request, so an edit
//! takes effect at once, for the stored history too.

use std::{collections::BTreeMap, path::Path};

use serde::Deserialize;

/// Looked for in the database's directory.
pub(crate) const FILE_NAME: &str = "key-quota-weights.json";
const BUILT_IN: &str = include_str!("key-quota-weights.json");

/// Cost per million tokens.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenRates {
    input: f64,
    cached_input: f64,
    output: f64,
}

#[derive(Debug, Clone, Deserialize)]
struct ModelRates {
    #[serde(flatten)]
    rates: TokenRates,
    /// Multipliers by service tier that replace the shared ones for this model.
    #[serde(default)]
    tiers: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Weights {
    /// Rates for a model without an entry, on the same scale as the entries.
    fallback: TokenRates,
    /// Multipliers by service tier, as logged; an unlisted tier multiplies by one.
    #[serde(default)]
    tiers: BTreeMap<String, f64>,
    /// Keyed by model name as logged. A dated snapshot such as `name-2026-01-01`
    /// uses the entry for `name`.
    #[serde(default)]
    models: BTreeMap<String, ModelRates>,
}

impl Weights {
    pub(crate) fn built_in() -> Self {
        Self::parse(BUILT_IN).expect("the built-in weights file is valid")
    }

    /// Reads [`FILE_NAME`] in `dir`. A missing file means the built-in values;
    /// so does an unusable one, with a warning, so the view keeps working.
    pub(crate) fn load(dir: &Path) -> Self {
        let path = dir.join(FILE_NAME);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Self::built_in(),
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "cannot read key quota weights; using built-in values");
                return Self::built_in();
            }
        };
        Self::parse(&text).unwrap_or_else(|reason| {
            tracing::warn!(path = %path.display(), %reason, "invalid key quota weights; using built-in values");
            Self::built_in()
        })
    }

    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        let weights: Self = serde_json::from_str(text).map_err(|error| error.to_string())?;
        let rates = std::iter::once(("fallback", &weights.fallback)).chain(
            weights
                .models
                .iter()
                .map(|(name, model)| (name.as_str(), &model.rates)),
        );
        for (name, rates) in rates {
            let usable = |value: f64| value.is_finite() && value >= 0.0;
            if !(usable(rates.input) && usable(rates.cached_input) && usable(rates.output)) {
                return Err(format!("rates of {name} must be zero or more"));
            }
        }
        let multipliers = weights
            .tiers
            .iter()
            .chain(weights.models.values().flat_map(|model| &model.tiers));
        for (tier, multiplier) in multipliers {
            if !(multiplier.is_finite() && *multiplier > 0.0) {
                return Err(format!("multiplier of tier {tier} must be above zero"));
            }
        }
        Ok(weights)
    }

    /// Whether `model` has its own entry rather than the fallback rates.
    pub(crate) fn prices(&self, model: &str) -> bool {
        self.model(model).is_some()
    }

    /// Estimated cost of one attempt. The unit is arbitrary.
    pub(crate) fn cost(
        &self,
        model: &str,
        tier: Option<&str>,
        (uncached_input, cached_input, output): (u64, u64, u64),
    ) -> f64 {
        let entry = self.model(model);
        let rates = entry.map_or(&self.fallback, |entry| &entry.rates);
        let multiplier = tier
            .and_then(|tier| {
                entry
                    .and_then(|entry| entry.tiers.get(tier))
                    .or_else(|| self.tiers.get(tier))
            })
            .copied()
            .unwrap_or(1.0);
        (uncached_input as f64 * rates.input
            + cached_input as f64 * rates.cached_input
            + output as f64 * rates.output)
            * multiplier
    }

    /// The exact entry, or else the longest one that `model` extends with `-…`.
    fn model(&self, model: &str) -> Option<&ModelRates> {
        self.models.get(model).or_else(|| {
            self.models
                .iter()
                .filter(|(name, _)| {
                    model
                        .strip_prefix(name.as_str())
                        .is_some_and(|rest| rest.starts_with('-'))
                })
                .max_by_key(|(name, _)| name.len())
                .map(|(_, entry)| entry)
        })
    }
}
