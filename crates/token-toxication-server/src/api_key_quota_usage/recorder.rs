//! Keeps each cycle's per-key usage in the fork's own tables.
//!
//! Once a minute, every Codex subscription account with a new quota sample has
//! its cycles recomputed from the samples and the request logs, and the stored
//! rows of each cycle replaced. Nothing is settled incrementally, so a log row
//! that arrives late is picked up by the next pass.
//!
//! What is stored are facts: each span's rise and what each key sent in it, by
//! model and service tier. No weights go in, so changing the weights file
//! needs no rewrite; readers apply the weights in force.
//!
//! A cycle is stored as closed once it has ended and no request of it can
//! still be running. A closed cycle is final. Upstream prunes the samples it
//! came from after 90 days, and it could not be rebuilt then.

use std::{
    collections::HashMap,
    sync::atomic::{AtomicI64, Ordering},
    time::Duration as StdDuration,
};

use chrono::{DateTime, Duration, Utc};
use rusqlite::params;

use super::{LOOKBACK_DAYS, SETTLE_SECONDS, caps, cycles, load, running_since};
use crate::{AppState, codex_subscription::is_codex_subscription_auth, db::Db, error::AppError};

const TICK: StdDuration = StdDuration::from_secs(60);
/// How far back the first pass of a process reads. Upstream prunes samples
/// after 90 days, counted from the newest one. This stays clearly inside that,
/// so in an old database the cycle cut by the window always has an earlier
/// sample that marks it as incomplete, rather than passing for a whole cycle.
const HISTORY_DAYS: i64 = 80;
/// The analytics reader serves one query at a time and gives each five
/// seconds. Short reads keep the analytics page and the live view responsive.
const CHUNK_DAYS: i64 = 4;

/// When the recorder last completed a pass, in milliseconds; zero before the first.
static LAST_PASS_MS: AtomicI64 = AtomicI64::new(0);

/// `None` until the recorder has completed a pass in this process.
pub(crate) fn last_pass_at() -> Option<DateTime<Utc>> {
    match LAST_PASS_MS.load(Ordering::Relaxed) {
        0 => None,
        millis => DateTime::from_timestamp_millis(millis),
    }
}

pub fn spawn(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        // Caps apply from what is already stored, before the first pass, which
        // can take a while.
        refresh_caps(&state).await;
        let mut interval = tokio::time::interval(TICK);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut shutdown = state.shutdown.subscribe();
        // The latest sample each account was recorded up to.
        let mut recorded = HashMap::<String, i64>::new();
        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow_and_update() {
                        break;
                    }
                }
                _ = interval.tick() => {
                    tokio::select! {
                        _ = shutdown.changed() => break,
                        _ = record_accounts(&state, &mut recorded) => {}
                    }
                }
            }
        }
    })
}

async fn record_accounts(state: &AppState, recorded: &mut HashMap<String, i64>) {
    let latest = async {
        state.db.ensure_key_quota_tables().await?;
        let accounts = state.db.list_provider_accounts().await?;
        let latest = state
            .db
            .analytics
            .read(|conn| {
                conn.prepare(
                    "SELECT account_id, MAX(started_at) FROM quota_capacity_samples
                     GROUP BY account_id",
                )?
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })?
                .collect::<Result<HashMap<_, _>, _>>()
            })
            .await?;
        Ok::<_, AppError>((accounts, latest))
    };
    let (accounts, latest) = match latest.await {
        Ok(found) => found,
        Err(error) => {
            tracing::warn!(%error, "key quota recorder could not list accounts");
            return;
        }
    };
    let now = Utc::now();
    let settle = Duration::from_std(state.relay_stream_max_duration).unwrap_or(Duration::days(1));
    for account in accounts {
        if !is_codex_subscription_auth(&account.auth_mode) {
            continue;
        }
        let Some(&sample) = latest.get(&account.id) else {
            continue;
        };
        let known = recorded.get(&account.id).copied();
        if known == Some(sample) {
            continue;
        }
        let pass = Pass {
            now,
            running_since: running_since(state, &account.id, now),
            settle,
            // The first pass of a process covers what an earlier run missed.
            history_days: if known.is_none() {
                HISTORY_DAYS
            } else {
                LOOKBACK_DAYS
            },
        };
        match record_account(&state.db, &account.id, pass).await {
            Ok(_) => {
                recorded.insert(account.id, sample);
            }
            Err(error) => {
                tracing::warn!(account_id = %account.id, %error, "key quota recorder failed");
            }
        }
    }
    LAST_PASS_MS.store(now.timestamp_millis(), Ordering::Relaxed);
    refresh_caps(state).await;
}

async fn refresh_caps(state: &AppState) {
    if let Err(error) = caps::refresh(state).await {
        tracing::warn!(%error, "key cap refresh failed");
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Pass {
    pub now: DateTime<Utc>,
    pub running_since: Option<DateTime<Utc>>,
    /// How long after its last sample an ended cycle can still gain a log row.
    pub settle: Duration,
    pub history_days: i64,
}

/// Recomputes the account's cycles and stores them. Returns how many were written.
pub(crate) async fn record_account(
    db: &Db,
    account_id: &str,
    pass: Pass,
) -> Result<usize, AppError> {
    let from = pass.now - Duration::days(pass.history_days);
    let (mut samples, mut attempts) = (Vec::new(), Vec::new());
    let mut start = from;
    while start <= pass.now {
        let end = start + Duration::days(CHUNK_DAYS);
        let account = account_id.to_owned();
        let (chunk_samples, chunk_attempts) = db
            .analytics
            .read(move |conn| {
                // The last chunk is open-ended: rows keep arriving.
                let until = (end <= pass.now).then_some(end);
                load(conn, &account, start, until)
            })
            .await?;
        samples.extend(chunk_samples);
        attempts.extend(chunk_attempts);
        start = end;
    }
    let account = account_id.to_owned();
    let truncated = db
        .analytics
        .read(move |conn| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM quota_capacity_samples
                               WHERE account_id = ?1 AND started_at < ?2)",
                params![account, from.timestamp_millis()],
                |row| row.get::<_, bool>(0),
            )
        })
        .await?;

    let mut written = 0;
    for cycle in cycles(&samples, &attempts, pass.running_since, truncated) {
        // A view that starts part-way through a cycle must not replace what an
        // earlier, complete view stored.
        if !cycle.complete {
            continue;
        }
        // An unused window has no fixed reset time, so it has no identity yet.
        if !cycle.ended && cycle.used_percent <= 0.0 {
            continue;
        }
        let closed = cycle.ended
            && pass.now - cycle.observed_at > pass.settle + Duration::seconds(SETTLE_SECONDS);
        if db
            .store_key_quota_cycle(account_id, &cycle, closed, pass.now)
            .await?
        {
            written += 1;
        }
    }
    Ok(written)
}
