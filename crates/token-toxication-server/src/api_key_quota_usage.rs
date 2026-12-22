//! Rough per-API-key share of a Codex subscription account's weekly quota.
//!
//! Upstream reports one used percentage per account, never per key. This
//! module splits the rise of that percentage between the relay API keys that
//! used the account, and reports the rest as external use.
//!
//! It reads the samples that `quota_capacity` already stores
//! (`quota_capacity_samples`) and the attempt rows in `request_logs`, through
//! the analytics reader so the scan never waits on, or holds, the relay
//! connection. The live view is computed on request. [`recorder`] also keeps
//! each cycle in the fork's own tables (`store.rs`), as facts only: the rise
//! of each span and what each key sent in it. Percentages are worked out from
//! those facts with the weights in force when they are read, so a change of
//! weights applies to the stored history as well.
//!
//! Method, for the account's current weekly cycle:
//!
//! - A sample is *quiet* when no attempt was running while it was taken and
//!   none finished in the `SETTLE_SECONDS` before it. Upstream percentages lag
//!   behind requests, so only quiet samples are trusted as boundaries.
//! - The rise between two consecutive quiet samples goes to the keys whose
//!   attempts finished in that span. One key takes all of it; several keys
//!   share it in proportion to the estimated cost of their attempts (see
//!   [`weights`]). A rise in a span without attempts is external use.
//! - The span after the last quiet sample is provisional: it is split the same
//!   way, and a rise that no finished attempt explains is reported as pending.
//!
//! Percentages are whole numbers upstream, so a key can be off by about one
//! point per span. The error moves between neighbouring spans and does not
//! accumulate over the cycle.
//!
//! Use of the account outside this relay is only visible in spans without
//! attempts. When it overlaps relay use, the keys in that span are charged for
//! it: upstream reports one total, so the two cannot be told apart here.
//!
//! Besides the admin endpoints, `GET /key-usage` ([`public_routes`]) lets any
//! active relay API key read the stored cycles of every Codex subscription
//! account, other keys included, for a separate page that relay users sign in
//! to with their own key.
//!
//! [`caps`] uses the stored cycles to stop a key from using an account once
//! the key's share there reaches a cap set by the admin.

pub(crate) mod caps;
mod recorder;
mod weights;

use std::collections::{BTreeMap, BTreeSet};

use axum::{
    Json, Router,
    extract::{Path, State},
    http::HeaderMap,
    routing::get,
};
use chrono::{DateTime, Duration, Utc};
use rusqlite::{Connection, params};
use serde::Serialize;

pub use self::caps::admin_routes;
pub use self::recorder::spawn;
use self::weights::Weights;
use crate::{
    AppState, codex_subscription::is_codex_subscription_auth, db::Db, error::AppError,
    relay_attempt::authenticate_relay_api_key,
};

const WEEK_SECONDS: i64 = 604_800;
/// `reset_at` is recomputed per sample and drifts by a few seconds; same rule
/// as `quota_capacity`.
const RESET_TOLERANCE_SECONDS: i64 = 120;
const SETTLE_SECONDS: i64 = 30;
/// One weekly cycle plus slack, so the scan stays bounded.
const LOOKBACK_DAYS: i64 = 8;

/// One observation of the weekly window of the default `codex` limit.
#[derive(Debug, Clone)]
pub(crate) struct WeeklySample {
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    /// Used percentage, 0 to 100.
    pub used: f64,
    pub reset_at: DateTime<Utc>,
}

/// One relay attempt on the account, successful or not.
#[derive(Debug, Clone)]
pub(crate) struct Attempt {
    pub api_key_id: String,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub uncached_input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub model: String,
    /// Service tier as logged; empty when the attempt named none.
    pub tier: String,
    /// The upstream accepted the attempt (2xx, or output had started), so it
    /// consumed quota even when no token usage was recorded.
    pub ran: bool,
}

/// A key's usage on one model and service tier.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelUsage {
    pub model: String,
    /// As logged; empty when the attempts named none.
    pub service_tier: String,
    pub points: f64,
    /// Attempts, including failed ones.
    pub requests: u64,
    pub uncached_input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyUsage {
    pub api_key_id: String,
    /// `None` when the key has been deleted.
    pub name: Option<String>,
    /// Percentage points of the account's weekly quota attributed to this key,
    /// including `provisional_points`.
    pub points: f64,
    /// The part of `points` that comes from the span after the last quiet sample.
    pub provisional_points: f64,
    /// Attempts in the cycle, including failed ones.
    pub requests: u64,
    pub uncached_input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    /// The same usage by model and service tier, largest `points` first.
    pub models: Vec<ModelUsage>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CycleUsage {
    pub cycle_started_at: DateTime<Utc>,
    pub cycle_reset_at: DateTime<Utc>,
    /// When the latest sample was taken.
    pub observed_at: DateTime<Utc>,
    /// The account's used percentage in the latest sample.
    pub used_percent: f64,
    /// The part of `used_percent` already used when the cycle began: zero
    /// after a reset, more when quota came back part-way through a window.
    /// It belongs to no key, so the keys, `external_points`, `pending_points`
    /// and this add up to `used_percent`.
    pub start_percent: f64,
    /// Sorted by `points`, largest first.
    pub keys: Vec<KeyUsage>,
    /// Points that rose while no relay attempt explains them.
    pub external_points: f64,
    /// Points after the last quiet sample that no finished attempt explains
    /// yet, usually because the requests are still running.
    pub pending_points: f64,
    /// Models used in the cycle that the weights file has no entry for.
    pub unpriced_models: Vec<String>,
}

/// A cycle as stored by the recorder.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedCycle {
    /// When the cycle's first sample was taken; identifies the cycle.
    pub first_sample_at: DateTime<Utc>,
    /// The cycle has ended and its stored facts are final. Its percentages
    /// are still worked out with the weights now in force.
    pub closed: bool,
    #[serde(flatten)]
    pub usage: CycleUsage,
    /// What each model and service tier used on its own; see [`model_rates`].
    pub model_rates: Vec<ModelRate>,
}

/// How far the weekly percentage rose while one model and service tier was the
/// only one that ran, and what was sent meanwhile. Summed over cycles, it
/// estimates how many tokens of that model one percentage point buys. Unlike
/// [`ModelUsage::points`], no weights go into `points`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRate {
    pub model: String,
    /// As logged; empty when the attempts named none.
    pub service_tier: String,
    /// Settled spans in which only this model and tier ran, with or without a
    /// rise: upstream percentages are whole numbers, so spans without one
    /// carry use that the next rise pays for.
    pub spans: u64,
    /// Percentage points the account's weekly usage rose over those spans.
    pub points: f64,
    /// Attempts the upstream accepted in those spans.
    pub requests: u64,
    pub uncached_input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    /// The tokens' estimated cost with the weights now in force, per million
    /// tokens of the weights file's rates: credits with the built-in file.
    pub cost: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexKeyUsageCyclesResponse {
    pub account_id: String,
    /// When the recorder last completed a pass; `None` if it has not run
    /// since the server started.
    pub recorded_at: Option<DateTime<Utc>>,
    /// Newest first.
    pub cycles: Vec<RecordedCycle>,
}

/// The most stored cycles one response lists.
const CYCLES_LISTED: u32 = 60;

/// What `GET /key-usage` returns to a relay API key.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayKeyUsageResponse {
    /// The key that asked.
    pub me: RelayKeyIdentity,
    /// When the recorder last completed a pass; `None` if it has not run
    /// since the server started.
    pub recorded_at: Option<DateTime<Utc>>,
    /// Every active Codex subscription account, newest first.
    pub accounts: Vec<AccountCycles>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayKeyIdentity {
    pub id: String,
    pub name: String,
}

/// An account's stored cycles, as the admin cycles endpoint lists them.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountCycles {
    pub id: String,
    pub name: String,
    /// Newest first.
    pub cycles: Vec<RecordedCycle>,
}

/// What one key sent on one model and service tier within a span.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct SpanPart {
    pub api_key_id: String,
    pub model: String,
    /// As logged; empty when the attempts named none.
    pub tier: String,
    /// Attempts, including failed ones.
    pub requests: u64,
    /// Attempts the upstream accepted; see [`Attempt::ran`].
    pub ran: u64,
    pub uncached_input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
}

/// A stretch of a cycle between two samples that can be trusted: how far the
/// weekly percentage rose over it, and the attempts that explain the rise.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Span {
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    /// Percentage points, zero or more.
    pub rise: f64,
    /// The span ends at a sample taken while requests were running, or after
    /// the latest sample, so its rise and attempts may still change.
    pub provisional: bool,
    /// Sorted by key, model and tier.
    pub parts: Vec<SpanPart>,
}

/// One cycle found in a run of samples. It holds facts only: no weights go
/// into it, so it can be stored and summarized later with any weights.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Cycle {
    /// `started_at` of the cycle's first sample. It identifies the cycle
    /// however often it is recomputed; `started_at` below is derived from the
    /// reset time and drifts with it by a few seconds.
    pub first_sample_at: DateTime<Utc>,
    /// A later cycle exists, so this one no longer grows.
    pub ended: bool,
    /// False when the samples given may begin part-way through the cycle, so
    /// its figures are a lower bound.
    pub complete: bool,
    pub started_at: DateTime<Utc>,
    pub reset_at: DateTime<Utc>,
    /// When the cycle's latest sample was taken.
    pub observed_at: DateTime<Utc>,
    /// The used percentage in that sample.
    pub used_percent: f64,
    /// The used percentage when the cycle began: zero after a reset, more when
    /// quota came back part-way through a window. No span accounts for it.
    pub start_percent: f64,
    /// Spans with a rise or with attempts, oldest first.
    pub spans: Vec<Span>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexKeyUsageResponse {
    pub account_id: String,
    /// Requests running on the account now. While above zero the latest
    /// figures are provisional.
    pub running_requests: u32,
    /// `None` when the account has no weekly sample in the last eight days.
    pub cycle: Option<CycleUsage>,
}

/// Every cycle in `samples` that used any quota, oldest first by first sample,
/// and the current one even when unused. `samples` must be sorted by
/// `started_at`; `attempts` may be in any order. `truncated` says that older
/// samples exist than the ones given, so the first cycle may be cut short.
///
/// Samples are grouped into weekly windows by the reset time they report;
/// requests by time. A window's reset time is fixed at its first use, a week
/// after it, so a window covers the week back from its reset time, cut short
/// where the next one begins. Within a window, a drop in the percentage is
/// quota coming back part-way, and starts a new cycle from the level it leaves.
/// Upstream sometimes reports an old window again for a few minutes around a
/// reset: such a sample goes to its own window, so it neither splits a cycle
/// nor counts as use. The latest sample decides which cycle is current, so a
/// window reported again is current again until a later one is.
///
/// Running requests have no attempt row yet. `running_since` is the earliest
/// time one of them can have started, or `None` when the account is idle;
/// samples from then on are not trusted as boundaries.
pub(crate) fn cycles(
    samples: &[WeeklySample],
    attempts: &[Attempt],
    running_since: Option<DateTime<Utc>>,
    truncated: bool,
) -> Vec<Cycle> {
    let Some(last) = samples.len().checked_sub(1) else {
        return Vec::new();
    };
    let near = |left: DateTime<Utc>, right: DateTime<Utc>| {
        (left - right).num_seconds().abs() <= RESET_TOLERANCE_SECONDS
    };

    // Windows, by reset time. At 0% upstream reports a week from now on every
    // sample, so only a sample with use names a window; the latest reset time
    // reported for a window counts, as it drifts by seconds.
    let mut windows: Vec<DateTime<Utc>> = Vec::new();
    let mut window_of: Vec<Option<usize>> = vec![None; samples.len()];
    for (index, sample) in samples.iter().enumerate() {
        if sample.used <= 0.0 {
            continue;
        }
        let known = windows
            .iter()
            .rposition(|&reset_at| near(reset_at, sample.reset_at));
        // A reset time that moves while the percentage carries on, before the
        // old reset time, is the window's boundary moving: it does not end.
        let moved = || {
            let previous = index.checked_sub(1)?;
            let window = window_of[previous]?;
            let before = &samples[previous];
            (sample.used >= before.used && before.reset_at > sample.started_at).then_some(window)
        };
        let window = known.or_else(moved).unwrap_or_else(|| {
            windows.push(sample.reset_at);
            windows.len() - 1
        });
        windows[window] = sample.reset_at;
        window_of[index] = Some(window);
    }
    // An unused sample reporting a window's reset time is that window's: its
    // reset time was fixed at first use, before the first percent showed.
    for (index, sample) in samples.iter().enumerate() {
        if window_of[index].is_none() {
            window_of[index] = windows
                .iter()
                .rposition(|&reset_at| near(reset_at, sample.reset_at));
        }
    }

    // Cycles: a window's samples in order, cut where the percentage drops.
    // Each is (its samples, the percentage already used when it began).
    let mut drafts: Vec<(Vec<usize>, f64)> = Vec::new();
    let mut open = std::collections::HashMap::<usize, usize>::new();
    for (index, window) in window_of.iter().enumerate() {
        let Some(window) = *window else { continue };
        match open.get(&window).copied() {
            Some(draft) => {
                let previous = drafts[draft].0[drafts[draft].0.len() - 1];
                if samples[index].used < samples[previous].used {
                    // Quota came back: the level the drop leaves was used
                    // before the new cycle, not in it.
                    drafts.push((vec![index], samples[index].used));
                    open.insert(window, drafts.len() - 1);
                } else {
                    drafts[draft].0.push(index);
                }
            }
            None => {
                drafts.push((vec![index], 0.0));
                open.insert(window, drafts.len() - 1);
            }
        }
    }
    // The latest sample in no window: a new window not used yet is current.
    if window_of[last].is_none() {
        let first = (0..last)
            .rev()
            .take_while(|&index| {
                window_of[index].is_none() && near(samples[index].reset_at, samples[last].reset_at)
            })
            .last()
            .unwrap_or(last);
        drafts.push(((first..=last).collect(), 0.0));
    }

    // A window covers the week back from its reset time; the earlier of two
    // reset times counts, so a boundary that moved later does not cut off the
    // cycle's earlier requests. An early reset starts a cycle less than a week
    // before its reset time, so a cycle cannot begin before the sample that
    // precedes its first.
    let started_at = |indices: &[usize]| {
        let (first, latest) = (indices[0], indices[indices.len() - 1]);
        let start =
            samples[first].reset_at.min(samples[latest].reset_at) - Duration::seconds(WEEK_SECONDS);
        match first.checked_sub(1) {
            Some(previous) => start.max(samples[previous].started_at),
            None => start,
        }
    };
    let mut attempts: Vec<&Attempt> = attempts.iter().collect();
    attempts.sort_by_key(|attempt| attempt.finished_at);
    let finished_by =
        |time: DateTime<Utc>| attempts.partition_point(|attempt| attempt.finished_at <= time);
    let starts: Vec<DateTime<Utc>> = drafts
        .iter()
        .map(|(indices, _)| started_at(indices))
        .collect();

    let mut cycles = Vec::new();
    for (position, (indices, start_percent)) in drafts.iter().enumerate() {
        let cycle: Vec<WeeklySample> = indices
            .iter()
            .map(|&index| samples[index].clone())
            .collect();
        let ended = !indices.contains(&last);
        if ended && cycle.iter().all(|sample| sample.used == 0.0) {
            continue;
        }
        let cycle_started_at = starts[position];
        let from = finished_by(cycle_started_at);
        // Requests that finished after an ended cycle's last sample but before
        // the next cycle began still belong to it.
        let to = match starts.get(position + 1) {
            Some(&next) => finished_by(next).max(from),
            None => attempts.len(),
        };
        let latest = &cycle[cycle.len() - 1];
        cycles.push(Cycle {
            first_sample_at: cycle[0].started_at,
            ended,
            complete: indices[0] > 0 || !truncated,
            started_at: cycle_started_at,
            reset_at: latest.reset_at,
            observed_at: latest.finished_at,
            used_percent: latest.used,
            start_percent: *start_percent,
            spans: spans(
                &cycle,
                (cycle_started_at, *start_percent),
                &attempts[from..to],
                if ended { None } else { running_since },
                ended,
            ),
        });
    }
    cycles
}

/// Cuts a cycle into spans. The cycle starts at `cycle_started_at` with
/// `start_percent` already used, zero unless the quota grew mid-window.
/// `attempts` are the cycle's own, sorted by `finished_at`.
fn spans(
    cycle: &[WeeklySample],
    (cycle_started_at, start_percent): (DateTime<Utc>, f64),
    attempts: &[&Attempt],
    running_since: Option<DateTime<Utc>>,
    ended: bool,
) -> Vec<Span> {
    let busy = busy_spans(attempts, running_since);
    let mut spans = Vec::new();
    // The first span runs from the cycle start.
    let mut baseline = start_percent;
    let mut boundary = cycle_started_at;
    let mut next_attempt = 0;
    for (index, sample) in cycle.iter().enumerate() {
        let last = index + 1 == cycle.len();
        let quiet = is_quiet(&busy, sample);
        if !quiet && !last {
            continue;
        }
        let span_end = next_attempt
            + attempts[next_attempt..]
                .partition_point(|attempt| attempt.finished_at <= sample.started_at);
        let mut explaining = attempts[next_attempt..span_end].to_vec();
        let mut later = Vec::new();
        if last {
            // Nothing follows the last sample of an ended cycle, so nothing in
            // it stays provisional: the requests running when it was taken
            // explain its rise too.
            let (running, rest): (Vec<&Attempt>, Vec<&Attempt>) = attempts[span_end..]
                .iter()
                .partition(|attempt| ended && !quiet && attempt.started_at <= sample.finished_at);
            explaining.extend(running);
            later = rest;
        }
        // A drop starts a new cycle, so this only guards the arithmetic.
        let rise = (sample.used - baseline).max(0.0);
        let provisional = !quiet && !ended;
        push_span(
            &mut spans,
            (boundary.min(sample.started_at), sample.started_at),
            rise,
            provisional,
            &explaining,
        );
        // Requests after the latest sample are not observed yet; after an
        // ended cycle's last sample they never will be. They carry no rise.
        if let Some(finished) = later.iter().map(|attempt| attempt.finished_at).max() {
            push_span(
                &mut spans,
                (sample.started_at, finished),
                0.0,
                !ended,
                &later,
            );
        }
        baseline = sample.used;
        boundary = sample.started_at;
        next_attempt = span_end;
    }
    spans
}

fn push_span(
    spans: &mut Vec<Span>,
    (started_at, ended_at): (DateTime<Utc>, DateTime<Utc>),
    rise: f64,
    provisional: bool,
    attempts: &[&Attempt],
) {
    if rise <= 0.0 && attempts.is_empty() {
        return;
    }
    let mut parts = BTreeMap::<(&str, &str, &str), SpanPart>::new();
    for attempt in attempts {
        let part = parts
            .entry((&attempt.api_key_id, &attempt.model, &attempt.tier))
            .or_default();
        part.requests += 1;
        part.ran += u64::from(attempt.ran);
        part.uncached_input_tokens += attempt.uncached_input_tokens;
        part.cached_input_tokens += attempt.cached_input_tokens;
        part.output_tokens += attempt.output_tokens;
    }
    let parts = parts
        .into_iter()
        .map(|((key, model, tier), part)| SpanPart {
            api_key_id: key.to_owned(),
            model: model.to_owned(),
            tier: tier.to_owned(),
            ..part
        });
    // Spans without a rise share nothing out; they only say what was sent. A
    // run of them is kept as one, so a cycle has a few hundred spans at most
    // however many samples it has.
    if let Some(previous) = spans.last_mut()
        && rise <= 0.0
        && previous.rise <= 0.0
        && previous.provisional == provisional
    {
        previous.ended_at = ended_at;
        for part in parts {
            let same = |other: &&mut SpanPart| {
                (&other.api_key_id, &other.model, &other.tier)
                    == (&part.api_key_id, &part.model, &part.tier)
            };
            match previous.parts.iter_mut().find(same) {
                Some(total) => {
                    total.requests += part.requests;
                    total.ran += part.ran;
                    total.uncached_input_tokens += part.uncached_input_tokens;
                    total.cached_input_tokens += part.cached_input_tokens;
                    total.output_tokens += part.output_tokens;
                }
                None => previous.parts.push(part),
            }
        }
        previous.parts.sort_by(|left, right| {
            (&left.api_key_id, &left.model, &left.tier).cmp(&(
                &right.api_key_id,
                &right.model,
                &right.tier,
            ))
        });
        return;
    }
    spans.push(Span {
        started_at,
        ended_at,
        rise,
        provisional,
        parts: parts.collect(),
    });
}

/// Splits each span's rise between the keys in it, with `weights`.
///
/// One key takes a span's whole rise. Several share it by the estimated cost
/// of what they sent. Attempts that ran but lost their usage (a client
/// disconnect, for example) share by count. Attempts that only failed explain
/// nothing, or a key bounced off an externally exhausted account would be
/// charged; a rise nothing explains is external use, or pending while the
/// span is provisional.
pub(crate) fn summarize(cycle: &Cycle, weights: &Weights) -> CycleUsage {
    let mut usage = CycleUsage {
        cycle_started_at: cycle.started_at,
        cycle_reset_at: cycle.reset_at,
        observed_at: cycle.observed_at,
        used_percent: cycle.used_percent,
        start_percent: cycle.start_percent,
        keys: Vec::new(),
        external_points: 0.0,
        pending_points: 0.0,
        unpriced_models: Vec::new(),
    };
    // Usage by key, model and service tier, in that order.
    let mut parts = BTreeMap::<(&str, &str, &str), ModelUsage>::new();
    let mut provisional_points = BTreeMap::<&str, f64>::new();
    let mut unpriced = BTreeSet::<&str>::new();
    for span in &cycle.spans {
        let costs: Vec<f64> = span
            .parts
            .iter()
            .map(|part| {
                let tokens = (
                    part.uncached_input_tokens,
                    part.cached_input_tokens,
                    part.output_tokens,
                );
                let tier = (!part.tier.is_empty()).then_some(part.tier.as_str());
                weights.cost(&part.model, tier, tokens)
            })
            .collect();
        let total_cost: f64 = costs.iter().sum();
        let ran: u64 = span.parts.iter().map(|part| part.ran).sum();
        for (part, cost) in span.parts.iter().zip(costs) {
            let share = if span.rise <= 0.0 {
                0.0
            } else if total_cost > 0.0 {
                span.rise * cost / total_cost
            } else if ran > 0 {
                span.rise * part.ran as f64 / ran as f64
            } else {
                0.0
            };
            let total = parts
                .entry((&part.api_key_id, &part.model, &part.tier))
                .or_default();
            total.points += share;
            total.requests += part.requests;
            total.uncached_input_tokens += part.uncached_input_tokens;
            total.cached_input_tokens += part.cached_input_tokens;
            total.output_tokens += part.output_tokens;
            if span.provisional {
                *provisional_points.entry(&part.api_key_id).or_default() += share;
            }
            if !weights.prices(&part.model) {
                unpriced.insert(&part.model);
            }
        }
        if span.rise > 0.0 && total_cost <= 0.0 && ran == 0 {
            if span.provisional {
                usage.pending_points += span.rise;
            } else {
                usage.external_points += span.rise;
            }
        }
    }

    let mut keys = BTreeMap::<&str, KeyUsage>::new();
    for ((key_id, model, tier), part) in parts {
        let key = keys.entry(key_id).or_default();
        key.points += part.points;
        key.requests += part.requests;
        key.uncached_input_tokens += part.uncached_input_tokens;
        key.cached_input_tokens += part.cached_input_tokens;
        key.output_tokens += part.output_tokens;
        key.models.push(ModelUsage {
            model: model.to_owned(),
            service_tier: tier.to_owned(),
            ..part
        });
    }
    usage.keys = keys
        .into_iter()
        .map(|(id, mut key)| {
            key.api_key_id = id.to_owned();
            key.provisional_points = provisional_points.get(id).copied().unwrap_or(0.0);
            key.models
                .sort_by(|left, right| right.points.total_cmp(&left.points));
            key
        })
        .collect();
    usage
        .keys
        .sort_by(|left, right| right.points.total_cmp(&left.points));
    usage.unpriced_models = unpriced.into_iter().map(str::to_owned).collect();
    usage
}

/// The cycle's use by model and service tier, from the settled spans in which
/// the attempts that ran were all on one model and tier; largest `points`
/// first. Spans with several models, provisional spans and spans where
/// nothing ran are left out, so the figures are a sample, not the cycle's
/// total. So are spans once the percentage has reached 100: it cannot rise
/// further, and their tokens would look free.
pub(crate) fn model_rates(cycle: &Cycle, weights: &Weights) -> Vec<ModelRate> {
    let mut rates = BTreeMap::<(&str, &str), ModelRate>::new();
    let mut reached = 0.0;
    for span in &cycle.spans {
        let capped = reached >= 100.0;
        reached += span.rise;
        if span.provisional || capped {
            continue;
        }
        let mut ran = span.parts.iter().filter(|part| part.ran > 0);
        let Some(first) = ran.next() else {
            continue;
        };
        let only = (first.model.as_str(), first.tier.as_str());
        if ran.any(|part| (part.model.as_str(), part.tier.as_str()) != only) {
            continue;
        }
        let rate = rates.entry(only).or_default();
        rate.spans += 1;
        rate.points += span.rise;
        for part in span.parts.iter().filter(|part| part.ran > 0) {
            let tokens = (
                part.uncached_input_tokens,
                part.cached_input_tokens,
                part.output_tokens,
            );
            let tier = (!part.tier.is_empty()).then_some(part.tier.as_str());
            rate.requests += part.ran;
            rate.uncached_input_tokens += tokens.0;
            rate.cached_input_tokens += tokens.1;
            rate.output_tokens += tokens.2;
            rate.cost += weights.cost(&part.model, tier, tokens) / 1_000_000.0;
        }
    }
    let mut rates: Vec<ModelRate> = rates
        .into_iter()
        .map(|((model, tier), rate)| ModelRate {
            model: model.to_owned(),
            service_tier: tier.to_owned(),
            ..rate
        })
        .collect();
    rates.sort_by(|left, right| right.points.total_cmp(&left.points));
    rates
}

/// Merged time spans during which a sample cannot be trusted: an attempt was
/// running, or finished less than `SETTLE_SECONDS` ago. Sorted and disjoint.
fn busy_spans(
    attempts: &[&Attempt],
    running_since: Option<DateTime<Utc>>,
) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
    let mut spans: Vec<_> = attempts
        .iter()
        .map(|attempt| {
            (
                attempt.started_at,
                attempt.finished_at + Duration::seconds(SETTLE_SECONDS),
            )
        })
        .chain(running_since.map(|since| (since, DateTime::<Utc>::MAX_UTC)))
        .collect();
    spans.sort();
    let mut merged: Vec<(DateTime<Utc>, DateTime<Utc>)> = Vec::new();
    for (start, end) in spans {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

fn is_quiet(busy: &[(DateTime<Utc>, DateTime<Utc>)], sample: &WeeklySample) -> bool {
    let before = busy.partition_point(|(start, _)| *start <= sample.finished_at);
    before == 0 || busy[before - 1].1 < sample.started_at
}

fn parse_time(value: Option<String>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(&value?)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

/// Reads the weekly samples taken and the attempts logged from `from` up to,
/// but not including, `until`; `None` reads to the end.
fn load(
    conn: &Connection,
    account_id: &str,
    from: DateTime<Utc>,
    until: Option<DateTime<Utc>>,
) -> Result<(Vec<WeeklySample>, Vec<Attempt>), rusqlite::Error> {
    let mut samples = Vec::new();
    // Both windows are extracted in SQL so the payload is never parsed in Rust.
    let mut stmt = conn.prepare(
        "SELECT s.started_at, s.finished_at,
                json_extract(l.value, '$.primaryWindow.usedPercent'),
                json_extract(l.value, '$.primaryWindow.limitWindowSeconds'),
                json_extract(l.value, '$.primaryWindow.resetAt'),
                json_extract(l.value, '$.secondaryWindow.usedPercent'),
                json_extract(l.value, '$.secondaryWindow.limitWindowSeconds'),
                json_extract(l.value, '$.secondaryWindow.resetAt')
         FROM quota_capacity_samples s, json_each(s.payload, '$.limits') l
         WHERE s.account_id = ?1 AND s.started_at >= ?2
           AND (?3 IS NULL OR s.started_at < ?3)
           AND json_extract(l.value, '$.limitId') = 'codex'
         ORDER BY s.started_at",
    )?;
    let mut rows = stmt.query(params![
        account_id,
        from.timestamp_millis(),
        until.map(|until| until.timestamp_millis())
    ])?;
    while let Some(row) = rows.next()? {
        let window = |offset: usize| -> Result<_, rusqlite::Error> {
            Ok((
                row.get::<_, Option<f64>>(2 + offset)?,
                row.get::<_, Option<i64>>(3 + offset)?,
                parse_time(row.get(4 + offset)?),
            ))
        };
        let (primary, secondary) = (window(0)?, window(3)?);
        // The weekly window is normally the secondary one, but an account with
        // a single window reports it as primary.
        let weekly = if primary.1 == Some(WEEK_SECONDS) {
            primary
        } else if matches!(secondary.1, Some(WEEK_SECONDS) | None) {
            secondary
        } else {
            continue;
        };
        let (Some(used), Some(reset_at)) = (weekly.0.filter(|used| used.is_finite()), weekly.2)
        else {
            continue;
        };
        let (Some(started_at), Some(finished_at)) = (
            DateTime::from_timestamp_millis(row.get(0)?),
            DateTime::from_timestamp_millis(row.get(1)?),
        ) else {
            continue;
        };
        samples.push(WeeklySample {
            started_at,
            finished_at,
            used,
            reset_at,
        });
    }

    let mut attempts = Vec::new();
    let mut stmt = conn.prepare(
        "SELECT api_key_id, input_tokens, cached_input_tokens, output_tokens, status_code,
                output_started, created_at, latency_ms,
                COALESCE(upstream_model, model, 'unknown'),
                CASE WHEN json_valid(request_summary)
                     THEN json_extract(request_summary, '$.serviceTier') END
         FROM request_logs
         WHERE provider_account_id = ?1 AND created_at >= ?2
           AND (?3 IS NULL OR created_at < ?3)",
    )?;
    let mut rows = stmt.query(params![
        account_id,
        from.to_rfc3339(),
        until.map(|until| until.to_rfc3339())
    ])?;
    while let Some(row) = rows.next()? {
        let Some(finished_at) = parse_time(row.get(6)?) else {
            continue;
        };
        let (input, cached): (u64, u64) = (row.get(1)?, row.get(2)?);
        let status: u16 = row.get(4)?;
        // `latency_ms` counts from acquiring the running-request slot, which is
        // when the attempt starts to occupy the account.
        let latency = Duration::milliseconds(row.get(7)?);
        let tier: Option<String> = row.get(9)?;
        attempts.push(Attempt {
            api_key_id: row.get(0)?,
            started_at: finished_at - latency,
            finished_at,
            // `input_tokens` includes the cached part.
            uncached_input_tokens: input.saturating_sub(cached),
            cached_input_tokens: cached,
            output_tokens: row.get(3)?,
            model: row.get(8)?,
            tier: tier.unwrap_or_default(),
            ran: (200..300).contains(&status) || row.get(5)?,
        });
    }
    Ok((samples, attempts))
}

/// The account's current cycle, without key names. See [`cycles`] for
/// `running_since`.
pub(crate) async fn account_usage(
    db: &Db,
    account_id: &str,
    now: DateTime<Utc>,
    running_since: Option<DateTime<Utc>>,
    weights_dir: &std::path::Path,
) -> Result<Option<CycleUsage>, AppError> {
    let account_id = account_id.to_owned();
    let weights_dir = weights_dir.to_owned();
    db.analytics
        .read(move |conn| {
            let weights = Weights::load(&weights_dir);
            let from = now - Duration::days(LOOKBACK_DAYS);
            let (samples, attempts) = load(conn, &account_id, from, None)?;
            Ok(cycles(&samples, &attempts, running_since, false)
                .into_iter()
                .find(|cycle| !cycle.ended)
                .map(|cycle| summarize(&cycle, &weights)))
        })
        .await
}

/// The directory the weights file is looked for in: the database's.
fn weights_dir(state: &AppState) -> &std::path::Path {
    let database = &state.config.database_path;
    database.parent().unwrap_or(database)
}

/// The earliest time a request now running on the account can have started.
fn running_since(state: &AppState, account_id: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let running = state.account_concurrency.load(account_id).running;
    // A running request cannot be older than the relay's stream limit.
    (running > 0).then(|| {
        Duration::from_std(state.relay_stream_max_duration)
            .map_or(now - Duration::days(LOOKBACK_DAYS), |limit| now - limit)
    })
}

async fn require_codex_subscription(state: &AppState, id: &str) -> Result<(), AppError> {
    let account = state
        .db
        .get_provider_account(id)
        .await?
        .ok_or_else(|| AppError::NotFound("provider account not found".into()))?;
    if !is_codex_subscription_auth(&account.auth_mode) {
        return Err(AppError::BadRequest(
            "key usage is only available for Codex subscription accounts".into(),
        ));
    }
    Ok(())
}

/// Sets each key's current name; a deleted key keeps `None`.
async fn name_keys(
    state: &AppState,
    keys: impl Iterator<Item = &mut KeyUsage>,
) -> Result<(), AppError> {
    let names: BTreeMap<String, String> = state
        .db
        .list_api_keys()
        .await?
        .into_iter()
        .map(|key| (key.id, key.name))
        .collect();
    for key in keys {
        key.name = names.get(&key.api_key_id).cloned();
    }
    Ok(())
}

/// `GET /admin/api/provider-accounts/{id}/codex/key-usage`
///
/// Reads local data only; it never queries upstream.
pub async fn get_codex_key_usage(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<CodexKeyUsageResponse>, AppError> {
    require_codex_subscription(&state, &id).await?;
    let now = Utc::now();
    let running_requests = state.account_concurrency.load(&id).running;
    let running_since = running_since(&state, &id, now);
    let mut cycle = account_usage(&state.db, &id, now, running_since, weights_dir(&state)).await?;
    if let Some(cycle) = &mut cycle {
        name_keys(&state, cycle.keys.iter_mut()).await?;
    }
    Ok(Json(CodexKeyUsageResponse {
        running_requests,
        account_id: id,
        cycle,
    }))
}

/// The cycles the recorder has stored for the account, newest first,
/// summarized with the weights now in force. Keys are not named yet.
async fn recorded_cycles(
    state: &AppState,
    account_id: &str,
) -> Result<Vec<RecordedCycle>, AppError> {
    let (account_id, directory) = (account_id.to_owned(), weights_dir(state).to_owned());
    state
        .db
        .analytics
        .read(move |conn| {
            let weights = Weights::load(&directory);
            let stored = Db::read_key_quota_cycles(conn, &account_id, CYCLES_LISTED)?;
            Ok(stored
                .into_iter()
                .map(|(cycle, closed)| RecordedCycle {
                    first_sample_at: cycle.first_sample_at,
                    closed,
                    usage: summarize(&cycle, &weights),
                    model_rates: model_rates(&cycle, &weights),
                })
                .collect())
        })
        .await
}

/// `GET /admin/api/provider-accounts/{id}/codex/key-usage/cycles`
///
/// The cycles the recorder has stored for the account, summarized with the
/// weights now in force.
pub async fn get_codex_key_usage_cycles(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<CodexKeyUsageCyclesResponse>, AppError> {
    require_codex_subscription(&state, &id).await?;
    state.db.ensure_key_quota_tables().await?;
    let mut cycles = recorded_cycles(&state, &id).await?;
    let keys = cycles.iter_mut().flat_map(|cycle| &mut cycle.usage.keys);
    name_keys(&state, keys).await?;
    Ok(Json(CodexKeyUsageCyclesResponse {
        account_id: id,
        recorded_at: recorder::last_pass_at(),
        cycles,
    }))
}

/// Routes for relay API keys rather than the admin. `lib.rs` merges them
/// into the app beside `/provider-accounts/quota`.
pub fn public_routes() -> Router<AppState> {
    Router::new().route("/key-usage", get(get_key_usage))
}

/// `GET /key-usage`
///
/// Any active relay API key may read every active Codex subscription
/// account's stored cycles, other keys' use included. Reads local data only;
/// it never queries upstream. The key comes in a header only, never `?key=`,
/// so it stays out of access logs.
pub async fn get_key_usage(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<RelayKeyUsageResponse>, AppError> {
    let key = authenticate_relay_api_key(&state, &headers, None).await?;
    state.db.ensure_key_quota_tables().await?;
    let mut accounts = Vec::new();
    for account in state.db.list_provider_accounts().await? {
        if !account.is_active || !is_codex_subscription_auth(&account.auth_mode) {
            continue;
        }
        // One account at a time: the analytics reader serves one query at a
        // time and turns away callers that wait too long.
        let cycles = recorded_cycles(&state, &account.id).await?;
        accounts.push(AccountCycles {
            id: account.id,
            name: account.name,
            cycles,
        });
    }
    let keys = accounts
        .iter_mut()
        .flat_map(|account| &mut account.cycles)
        .flat_map(|cycle| &mut cycle.usage.keys);
    name_keys(&state, keys).await?;
    Ok(Json(RelayKeyUsageResponse {
        me: RelayKeyIdentity {
            id: key.view.id,
            name: key.view.name,
        },
        recorded_at: recorder::last_pass_at(),
        accounts,
    }))
}

#[cfg(test)]
mod tests;
