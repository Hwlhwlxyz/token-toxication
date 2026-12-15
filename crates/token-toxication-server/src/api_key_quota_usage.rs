//! Rough per-API-key share of a Codex subscription account's weekly quota.
//!
//! Upstream reports one used percentage per account, never per key. This
//! module splits the rise of that percentage between the relay API keys that
//! used the account, and reports the rest as external use.
//!
//! It is read-only and owns no tables. It reads the samples that
//! `quota_capacity` already stores (`quota_capacity_samples`) and the attempt
//! rows in `request_logs`, through the analytics reader so the scan never waits
//! on, or holds, the relay connection.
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

mod weights;

use std::collections::{BTreeMap, BTreeSet};

use axum::{
    Json,
    extract::{Path, State},
};
use chrono::{DateTime, Duration, Utc};
use rusqlite::{Connection, params};
use serde::Serialize;

use self::weights::Weights;
use crate::{AppState, codex_subscription::is_codex_subscription_auth, db::Db, error::AppError};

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
    /// Estimated quota cost from [`Weights::cost`], in an arbitrary unit.
    pub cost: f64,
    /// False when `cost` comes from the fallback rates.
    pub priced: bool,
    /// The upstream accepted the attempt (2xx, or output had started), so it
    /// consumed quota even when no token usage was recorded.
    pub ran: bool,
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

/// Splits the current cycle's rise between keys. `samples` must be sorted by
/// `started_at`; `attempts` may be in any order. Returns `None` without samples.
///
/// Running requests have no attempt row yet. `running_since` is the earliest
/// time one of them can have started, or `None` when the account is idle;
/// samples from then on are not trusted as boundaries.
pub(crate) fn attribute(
    samples: &[WeeklySample],
    attempts: &[Attempt],
    running_since: Option<DateTime<Utc>>,
) -> Option<CycleUsage> {
    let latest = samples.last()?;
    // A cycle starts where the reset time moves and the percentage starts
    // over, or the old reset time has passed. A reset time that moves while
    // the percentage carries on is a boundary change inside the cycle; an
    // unused window (0%) has no fixed reset time yet and restarts on every
    // sample.
    let starts_cycle = |pair: &[WeeklySample]| {
        let (previous, next) = (&pair[0], &pair[1]);
        (next.reset_at - previous.reset_at).num_seconds().abs() > RESET_TOLERANCE_SECONDS
            && (next.used < previous.used
                || previous.used == 0.0
                || previous.reset_at <= next.started_at)
    };
    let first = samples
        .windows(2)
        .rposition(starts_cycle)
        .map_or(0, |index| index + 1);
    let cycle = &samples[first..];
    // A reset time that moved later inside the cycle must not cut off the
    // cycle's earlier requests, so the earlier of the two reset times counts.
    // An early reset starts a cycle less than a week before its reset time,
    // so the cycle cannot begin before the last sample of the previous one.
    let mut cycle_started_at =
        latest.reset_at.min(cycle[0].reset_at) - Duration::seconds(WEEK_SECONDS);
    if let Some(previous) = first.checked_sub(1).map(|index| &samples[index]) {
        cycle_started_at = cycle_started_at.max(previous.started_at);
    }

    let mut attempts: Vec<&Attempt> = attempts
        .iter()
        .filter(|attempt| attempt.finished_at > cycle_started_at)
        .collect();
    attempts.sort_by_key(|attempt| attempt.finished_at);
    let busy = busy_spans(&attempts, running_since);

    let mut usage = CycleUsage {
        cycle_started_at,
        cycle_reset_at: latest.reset_at,
        observed_at: latest.finished_at,
        used_percent: latest.used,
        keys: Vec::new(),
        external_points: 0.0,
        pending_points: 0.0,
        unpriced_models: attempts
            .iter()
            .filter(|attempt| !attempt.priced)
            .map(|attempt| attempt.model.as_str())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(str::to_owned)
            .collect(),
    };
    let mut keys = BTreeMap::<&str, KeyUsage>::new();
    for &attempt in &attempts {
        let key = keys.entry(attempt.api_key_id.as_str()).or_default();
        key.requests += 1;
        key.uncached_input_tokens += attempt.uncached_input_tokens;
        key.cached_input_tokens += attempt.cached_input_tokens;
        key.output_tokens += attempt.output_tokens;
    }

    // The cycle starts at zero, so the first span runs from the cycle start.
    let mut baseline = 0.0;
    let mut next_attempt = 0;
    for (index, sample) in cycle.iter().enumerate() {
        let quiet = is_quiet(&busy, sample);
        if !quiet && index + 1 < cycle.len() {
            continue;
        }
        let span_end = next_attempt
            + attempts[next_attempt..]
                .partition_point(|attempt| attempt.finished_at <= sample.started_at);
        // A drop is an upstream correction, not negative use.
        let rise = (sample.used - baseline).max(0.0);
        let unexplained = split(rise, &attempts[next_attempt..span_end], !quiet, &mut keys);
        if quiet {
            usage.external_points += unexplained;
        } else {
            usage.pending_points += unexplained;
        }
        baseline = sample.used;
        next_attempt = span_end;
    }

    usage.keys = keys
        .into_iter()
        .map(|(id, mut key)| {
            key.api_key_id = id.to_owned();
            key
        })
        .collect();
    usage
        .keys
        .sort_by(|left, right| right.points.total_cmp(&left.points));
    Some(usage)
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

/// Adds each key's part of `rise` and returns the part no attempt explains.
fn split<'a>(
    rise: f64,
    span: &[&'a Attempt],
    provisional: bool,
    keys: &mut BTreeMap<&'a str, KeyUsage>,
) -> f64 {
    if rise <= 0.0 {
        return 0.0;
    }
    let total_cost: f64 = span.iter().map(|attempt| attempt.cost).sum();
    // Attempts that ran but lost their usage (a client disconnect, for
    // example) share by count. Attempts that only failed explain nothing, or
    // a key bounced off an externally exhausted account would be charged.
    let ran = span.iter().filter(|attempt| attempt.ran).count();
    if total_cost <= 0.0 && ran == 0 {
        return rise;
    }
    for &attempt in span {
        let part = if total_cost > 0.0 {
            rise * attempt.cost / total_cost
        } else if attempt.ran {
            rise / ran as f64
        } else {
            0.0
        };
        let key = keys.entry(attempt.api_key_id.as_str()).or_default();
        key.points += part;
        if provisional {
            key.provisional_points += part;
        }
    }
    0.0
}

fn parse_time(value: Option<String>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(&value?)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

/// Reads the weekly samples and the attempts of the last `LOOKBACK_DAYS`.
fn load(
    conn: &Connection,
    account_id: &str,
    now: DateTime<Utc>,
    weights: &Weights,
) -> Result<(Vec<WeeklySample>, Vec<Attempt>), rusqlite::Error> {
    let since = now - Duration::days(LOOKBACK_DAYS);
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
           AND json_extract(l.value, '$.limitId') = 'codex'
         ORDER BY s.started_at",
    )?;
    let mut rows = stmt.query(params![account_id, since.timestamp_millis()])?;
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
         FROM request_logs WHERE provider_account_id = ?1 AND created_at >= ?2",
    )?;
    let mut rows = stmt.query(params![account_id, since.to_rfc3339()])?;
    while let Some(row) = rows.next()? {
        let Some(finished_at) = parse_time(row.get(6)?) else {
            continue;
        };
        let (input, cached): (u64, u64) = (row.get(1)?, row.get(2)?);
        let status: u16 = row.get(4)?;
        // `latency_ms` counts from acquiring the running-request slot, which is
        // when the attempt starts to occupy the account.
        let latency = Duration::milliseconds(row.get(7)?);
        // `input_tokens` includes the cached part.
        let tokens: (u64, u64, u64) = (input.saturating_sub(cached), cached, row.get(3)?);
        let model: String = row.get(8)?;
        let tier: Option<String> = row.get(9)?;
        attempts.push(Attempt {
            api_key_id: row.get(0)?,
            started_at: finished_at - latency,
            finished_at,
            uncached_input_tokens: tokens.0,
            cached_input_tokens: tokens.1,
            output_tokens: tokens.2,
            cost: weights.cost(&model, tier.as_deref(), tokens),
            priced: weights.prices(&model),
            model,
            ran: (200..300).contains(&status) || row.get(5)?,
        });
    }
    Ok((samples, attempts))
}

/// Attribution for one account, without key names. See [`attribute`] for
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
            let (samples, attempts) = load(conn, &account_id, now, &weights)?;
            Ok(attribute(&samples, &attempts, running_since))
        })
        .await
}

/// `GET /admin/api/provider-accounts/{id}/codex/key-usage`
///
/// Reads local data only; it never queries upstream.
pub async fn get_codex_key_usage(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<CodexKeyUsageResponse>, AppError> {
    let account = state
        .db
        .get_provider_account(&id)
        .await?
        .ok_or_else(|| AppError::NotFound("provider account not found".into()))?;
    if !is_codex_subscription_auth(&account.auth_mode) {
        return Err(AppError::BadRequest(
            "key usage is only available for Codex subscription accounts".into(),
        ));
    }
    let now = Utc::now();
    let running_requests = state.account_concurrency.load(&id).running;
    // A running request cannot be older than the relay's stream limit.
    let running_since = (running_requests > 0).then(|| {
        Duration::from_std(state.relay_stream_max_duration)
            .map_or(now - Duration::days(LOOKBACK_DAYS), |limit| now - limit)
    });
    // The weights file sits beside the database.
    let database = &state.config.database_path;
    let weights_dir = database.parent().unwrap_or(database);
    let mut cycle = account_usage(&state.db, &id, now, running_since, weights_dir).await?;
    if let Some(cycle) = &mut cycle {
        let names: BTreeMap<String, String> = state
            .db
            .list_api_keys()
            .await?
            .into_iter()
            .map(|key| (key.id, key.name))
            .collect();
        for key in &mut cycle.keys {
            key.name = names.get(&key.api_key_id).cloned();
        }
    }
    Ok(Json(CodexKeyUsageResponse {
        running_requests,
        account_id: id,
        cycle,
    }))
}

#[cfg(test)]
mod tests;
