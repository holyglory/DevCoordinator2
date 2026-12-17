//! Preserve scalar display prices while accepting precise collector quantities.

use super::SourceCost;
use devcoordinator2_api::cost_component::{CostComponent, decode_cost_components};
use serde::{Deserialize, Deserializer, de::Error};
use std::collections::BTreeMap;

/// Reject a complete price for a different mix, even if its provider total
/// matches. Signed adjustments may cancel across buckets. Older sources omit
/// some detail rows, so compare those components only when supplied.
pub(super) fn matches_provider(cost: &SourceCost, tokens: &[super::Token]) -> bool {
    super::TOKEN_CATEGORIES.iter().all(|(category, field)| {
        use super::TokenField;
        let expected = match field {
            TokenField::Input => i128::from(cost.input_tokens),
            TokenField::CachedInput => i128::from(cost.cached_input_tokens),
            TokenField::CacheWrite => i128::from(cost.cache_write_tokens),
            TokenField::Output => i128::from(cost.output_tokens),
            TokenField::Reasoning => i128::from(cost.reasoning_tokens),
            TokenField::Total => i128::from(cost.provider_total_tokens),
        };
        let mut rows = tokens
            .iter()
            .filter(|row| row.category == *category)
            .peekable();
        if rows.peek().is_none() && !matches!(field, TokenField::Total) {
            return true;
        }
        rows.try_fold(0i128, |sum, row| sum.checked_add(row.measured_tokens)) == Some(expected)
    })
}

pub(super) fn validate_review_costs(review: &super::ReviewUsage) -> Result<(), String> {
    let outcomes = &review.outcomes;
    let costs = [
        &review.totals.cost,
        &outcomes.totals.cost,
        &outcomes.attributed.cost,
        &outcomes.unattributed.cost,
    ]
    .into_iter()
    .chain(review.activities.iter().map(|activity| &activity.cost))
    .chain(outcomes.rows.iter().map(|row| &row.effort.cost));
    for cost in costs.filter(|cost| !cost.is_empty()) {
        // Historical producers omitted components on some review rows. Keep
        // those rows readable without treating them as fully priced tasks.
        if cost.basis != "api_equivalent"
            || cost.currency != "USD"
            || !matches!(cost.status.as_str(), "complete" | "partial" | "unavailable")
            || cost
                .rate_card_refs
                .iter()
                .chain(&cost.rate_card_ref)
                .any(|card| {
                    card.trim().is_empty() || card.len() > 128 || card.chars().any(char::is_control)
                })
            || cost.unavailable_reasons.len() > 64
            || cost.unavailable_reasons.keys().any(|reason| {
                reason.is_empty()
                    || reason.len() > 64
                    || !reason
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            })
            || (cost.status == "complete"
                && cost.input_tokens.is_some()
                && cost.cached_input_tokens.is_some()
                && cost.cache_write_tokens.is_some()
                && cost.uncached_input_tokens.is_some()
                && cost.uncached_input_tokens != cost.uncached_input())
        {
            return Err("api_contract_unsupported".into());
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireSourceCost {
    basis: String,
    currency: String,
    status: String,
    processing_tier: String,
    estimated_usd_micros: Option<u64>,
    input_usd_micros: Option<CostComponent>,
    cached_input_usd_micros: Option<CostComponent>,
    cache_write_usd_micros: Option<CostComponent>,
    output_usd_micros: Option<CostComponent>,
    #[serde(default)]
    reasoning_usd_micros: Option<CostComponent>,
    input_tokens: i64,
    uncached_input_tokens: i64,
    cached_input_tokens: i64,
    cache_write_tokens: u64,
    output_tokens: i64,
    reasoning_tokens: i64,
    provider_total_tokens: u64,
    #[serde(default)]
    cache_write_unknown_observations: u64,
    #[serde(default)]
    unknown_tokens: u64,
    priced_observations: u64,
    unknown_observations: u64,
    rate_card_refs: Vec<String>,
    #[serde(default)]
    unavailable_reasons: BTreeMap<String, u64>,
}

impl<'de> Deserialize<'de> for SourceCost {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut value = WireSourceCost::deserialize(deserializer)?;
        if value.cache_write_unknown_observations > 0 {
            value.unavailable_reasons.insert(
                "cache_write_tokens_unknown".into(),
                value.cache_write_unknown_observations,
            );
            if value.status == "complete" {
                value.status = "partial".into();
            }
        }
        // Check the original shape before decoding inexact zeroes into
        // missing prices or dropping the separate reasoning component.
        let has_component_prices = value.input_usd_micros.is_some()
            || value.cached_input_usd_micros.is_some()
            || value.cache_write_usd_micros.is_some()
            || value.output_usd_micros.is_some()
            || value.reasoning_usd_micros.is_some();
        let [input, cached, write, output] = decode_cost_components(
            &value.status,
            [
                value.input_usd_micros,
                value.cached_input_usd_micros,
                value.cache_write_usd_micros,
                value.output_usd_micros,
            ],
        )
        .map_err(D::Error::custom)?;
        let _ = decode_cost_components(
            &value.status,
            [value.reasoning_usd_micros, None, None, None],
        )
        .map_err(D::Error::custom)?;
        Ok(Self {
            basis: value.basis,
            currency: value.currency,
            status: value.status,
            processing_tier: value.processing_tier,
            has_component_prices,
            estimated_usd_micros: value.estimated_usd_micros,
            input_usd_micros: input,
            cached_input_usd_micros: cached,
            cache_write_usd_micros: write,
            output_usd_micros: output,
            input_tokens: value.input_tokens,
            uncached_input_tokens: value.uncached_input_tokens,
            cached_input_tokens: value.cached_input_tokens,
            cache_write_tokens: value.cache_write_tokens,
            output_tokens: value.output_tokens,
            reasoning_tokens: value.reasoning_tokens,
            provider_total_tokens: value.provider_total_tokens,
            cache_write_unknown_observations: value.cache_write_unknown_observations,
            unknown_tokens: value.unknown_tokens,
            priced_observations: value.priced_observations,
            unknown_observations: value.unknown_observations,
            rate_card_refs: value.rate_card_refs,
            unavailable_reasons: value.unavailable_reasons,
        })
    }
}
