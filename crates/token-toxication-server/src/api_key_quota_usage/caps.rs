//! Per-key caps on a Codex subscription account's weekly quota.
//!
//! A cap says how much of one account's weekly quota one relay API key may
//! use, in percent. Once the key's share of the account's current cycle
//! reaches it, route selection stops offering that account to the key until
//! the cycle ends, even if the account has quota left: the point is to share
//! it out. A key without a cap on an account is not limited there, and a
//! disabled cap is kept without being applied.
//!
//! The share is the one the Key quota page shows for stored cycles: the
//! recorder's spans, summarized with the weights in force. Nothing new is
//! worked out here, and only the fork's own tables are read.
//!
//! The decision is kept in memory as a stop list, so route selection never
//! reads the database for it. The list is rebuilt per account at start-up,
//! after every recorder pass, and whenever an admin reads or changes the
//! account's caps; it lags the samples by a recorder pass or so.
//!
//! A stopped key may use the account again whenever the account's quota
//! grows: a reset on schedule, an early one, or quota coming back part-way
//! through a window with the reset time unchanged. Each starts a new cycle,
//! in which every key starts over from zero. The current cycle is the latest
//! stored one unless it has ended or its reset time has passed. A reset on
//! schedule frees the key at the reset time itself. Any other growth is seen
//! when a sample shows it: the recorder then marks the old cycle ended,
//! although a new, unused window is not stored until it reaches 1%. That
//! takes up to a sampling interval and a recorder pass, a few minutes while
//! the account is idle. There is no threshold: a drop of one point is
//! growth too.
//!
//! WebSocket connections that are already open keep their account. Only new
//! route selections are refused: new requests, retries, new connections and
//! model changes.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::{LazyLock, PoisonError, RwLock},
};

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, put},
};
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::{
    Cycle, CycleUsage, require_codex_subscription, summarize, weights::Weights, weights_dir,
};
use crate::{
    AppState,
    db::{Db, ProviderRouteSelection},
    error::AppError,
};

/// The shortest wait a refusal asks for, in seconds.
const MIN_RETRY_AFTER_SECONDS: i64 = 60;

/// One key's cap on one account, as stored.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct KeyAccountCap {
    pub api_key_id: String,
    pub account_id: String,
    /// Share of the account's weekly quota, in percent: above 0, at most 100.
    pub max_percent: f64,
    /// A disabled cap is kept but not applied.
    pub enabled: bool,
    pub updated_at: DateTime<Utc>,
}

/// Account id → key id → when the cycle in which the key reached its cap on
/// that account resets.
type StopList = HashMap<String, HashMap<String, DateTime<Utc>>>;

/// Replaced one account at a time, so readers of one database never touch
/// another's accounts.
static STOPPED: LazyLock<RwLock<StopList>> = LazyLock::new(Default::default);

/// Removes from `candidates`, the accounts that may serve `model` on
/// `wire_api`, those on which `api_key_id` has reached its cap. When that
/// leaves none, the request is refused with this feature's own 429, so the
/// client learns why and for how long. Two cases ask for a short wait
/// instead, because the key may get through elsewhere soon:
///
/// - An account in `excluded`, which this request already failed on, is not
///   capped for the key: a new request may get through there. The refusal
///   asks to retry in a minute.
/// - Another account for the model is rate limited for now, and so not among
///   the candidates. The candidates are left empty for upstream's own answer
///   to that, which asks to retry in a minute.
///
/// Otherwise the wait lasts until the first capped account resets.
pub(crate) async fn retain_allowed(
    db: &Db,
    wire_api: &str,
    model: &str,
    api_key_id: &str,
    candidates: &mut Vec<ProviderRouteSelection>,
    excluded: &HashSet<String>,
) -> Result<(), AppError> {
    let Some(retry_after) = drop_stopped(api_key_id, candidates, excluded) else {
        return Ok(());
    };
    if db.has_limited_provider_route(wire_api, model).await? {
        return Ok(());
    }
    tracing::info!(
        api_key_id,
        retry_after,
        "relay request refused because the API key reached its cap on every matching account"
    );
    Err(AppError::TooManyRequestsWithRetryAfter(
        "API key has used its share of this Codex account's weekly quota".into(),
        retry_after,
    ))
}

/// Removes the accounts on which the key is stopped. Returns the wait to ask
/// for, in seconds, when that leaves no candidate; see [`retain_allowed`].
fn drop_stopped(
    api_key_id: &str,
    candidates: &mut Vec<ProviderRouteSelection>,
    excluded: &HashSet<String>,
) -> Option<u64> {
    let now = Utc::now();
    let stopped = STOPPED.read().unwrap_or_else(PoisonError::into_inner);
    if stopped.is_empty() || candidates.is_empty() {
        return None;
    }
    // A reset time already passed means the list has not caught up yet.
    let stopped_until = |account_id: &str| {
        stopped
            .get(account_id)
            .and_then(|keys| keys.get(api_key_id))
            .copied()
            .filter(|reset_at| *reset_at > now)
    };
    let mut first_reset: Option<DateTime<Utc>> = None;
    candidates.retain(
        |candidate| match stopped_until(&candidate.account.account.id) {
            Some(reset_at) => {
                first_reset = Some(first_reset.map_or(reset_at, |first| first.min(reset_at)));
                false
            }
            None => true,
        },
    );
    let first_reset = first_reset?;
    if !candidates.is_empty() {
        return None;
    }
    let retry_after = if excluded
        .iter()
        .any(|account_id| stopped_until(account_id).is_none())
    {
        MIN_RETRY_AFTER_SECONDS
    } else {
        (first_reset - now)
            .num_seconds()
            .max(MIN_RETRY_AFTER_SECONDS)
    };
    Some(retry_after.unsigned_abs())
}

/// A cap and where its key stands in the account's current cycle.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapStatus {
    pub api_key_id: String,
    /// `None` when the key has been deleted.
    pub name: Option<String>,
    /// Share of the account's weekly quota, in percent.
    pub max_percent: f64,
    pub enabled: bool,
    /// The key's share of the current cycle, in percent of the account's
    /// weekly quota; 0 without a current cycle.
    pub used_percent: f64,
    /// The cap is enabled and reached: the account is not offered to the key
    /// until the cycle resets.
    pub stopped: bool,
    pub updated_at: DateTime<Utc>,
}

/// The account's current cycle, as the caps see it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapCycle {
    pub cycle_started_at: DateTime<Utc>,
    pub cycle_reset_at: DateTime<Utc>,
    /// When the cycle's latest stored sample was taken.
    pub observed_at: DateTime<Utc>,
    /// The account's used percentage in that sample.
    pub used_percent: f64,
    /// The part of it used before the cycle began: above zero when quota came
    /// back part-way through a window. No key's share includes it.
    pub start_percent: f64,
}

/// An account's caps and where they stand.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountCaps {
    pub account_id: String,
    /// `None` until the account's use in a cycle has been stored, and from
    /// the end of a cycle until the next one reaches 1%.
    pub cycle: Option<CapCycle>,
    /// Ordered by key id.
    pub caps: Vec<CapStatus>,
}

impl AccountCaps {
    /// The keys stopped on the account, with when they may use it again.
    fn stopped(&self) -> HashMap<String, DateTime<Utc>> {
        let Some(cycle) = &self.cycle else {
            return HashMap::new();
        };
        self.caps
            .iter()
            .filter(|cap| cap.stopped)
            .map(|cap| (cap.api_key_id.clone(), cycle.cycle_reset_at))
            .collect()
    }
}

/// How many of the latest stored cycles may hold the current one: a window
/// upstream reports again is at most a cycle or two back.
const CURRENT_AMONG: u32 = 3;

/// The current cycle among the latest stored ones, each with whether it is
/// closed: neither ended nor closed, and its reset time not passed. It is
/// usually the newest, but an older window upstream reports again is current
/// again until it has closed.
pub(crate) fn current_cycle(
    latest: impl IntoIterator<Item = (Cycle, bool)>,
    now: DateTime<Utc>,
) -> Option<Cycle> {
    latest
        .into_iter()
        .find(|(cycle, closed)| !closed && !cycle.ended && cycle.reset_at > now)
        .map(|(cycle, _)| cycle)
}

/// Where each of the account's caps stands against `usage`, its current cycle.
pub(crate) fn assess(
    account_id: &str,
    caps: &[KeyAccountCap],
    usage: Option<&CycleUsage>,
) -> AccountCaps {
    let used = |api_key_id: &str| {
        usage
            .and_then(|usage| usage.keys.iter().find(|key| key.api_key_id == api_key_id))
            .map_or(0.0, |key| key.points)
    };
    AccountCaps {
        account_id: account_id.to_owned(),
        cycle: usage.map(|usage| CapCycle {
            cycle_started_at: usage.cycle_started_at,
            cycle_reset_at: usage.cycle_reset_at,
            observed_at: usage.observed_at,
            used_percent: usage.used_percent,
            start_percent: usage.start_percent,
        }),
        caps: caps
            .iter()
            .filter(|cap| cap.account_id == account_id)
            .map(|cap| {
                let used_percent = used(&cap.api_key_id);
                CapStatus {
                    api_key_id: cap.api_key_id.clone(),
                    name: None,
                    max_percent: cap.max_percent,
                    enabled: cap.enabled,
                    used_percent,
                    stopped: cap.enabled && usage.is_some() && used_percent >= cap.max_percent,
                    updated_at: cap.updated_at,
                }
            })
            .collect(),
    }
}

/// The account's caps against its current cycle.
fn read_account(
    conn: &Connection,
    account_id: &str,
    caps: &[KeyAccountCap],
    weights: &Weights,
    now: DateTime<Utc>,
) -> Result<AccountCaps, rusqlite::Error> {
    let latest = Db::read_key_quota_cycles(conn, account_id, CURRENT_AMONG)?;
    let usage = current_cycle(latest, now).map(|cycle| summarize(&cycle, weights));
    Ok(assess(account_id, caps, usage.as_ref()))
}

/// Every account with a cap, against its current cycle.
fn read_capped_accounts(
    conn: &Connection,
    weights: &Weights,
    now: DateTime<Utc>,
) -> Result<Vec<AccountCaps>, rusqlite::Error> {
    let caps = Db::read_key_account_caps(conn, None)?;
    let accounts: BTreeSet<&str> = caps.iter().map(|cap| cap.account_id.as_str()).collect();
    accounts
        .into_iter()
        .map(|account_id| read_account(conn, account_id, &caps, weights, now))
        .collect()
}

/// Sets the account's entry in the stop list and logs the keys that changed.
fn replace_stopped(account_id: &str, stopped: HashMap<String, DateTime<Utc>>) {
    let before = {
        let mut list = STOPPED.write().unwrap_or_else(PoisonError::into_inner);
        let before = list.remove(account_id).unwrap_or_default();
        if !stopped.is_empty() {
            list.insert(account_id.to_owned(), stopped.clone());
        }
        before
    };
    for (api_key_id, reset_at) in &stopped {
        if !before.contains_key(api_key_id) {
            tracing::info!(
                account_id,
                api_key_id = api_key_id.as_str(),
                %reset_at,
                "API key reached its cap on a Codex account"
            );
        }
    }
    for api_key_id in before.keys().filter(|key| !stopped.contains_key(*key)) {
        tracing::info!(
            account_id,
            api_key_id = api_key_id.as_str(),
            "API key is no longer stopped on a Codex account"
        );
    }
}

/// Rebuilds the stop list for every account in the database: from the caps
/// and the stored cycles, in one read.
pub(crate) async fn refresh(state: &AppState) -> Result<(), AppError> {
    state.db.ensure_key_quota_tables().await?;
    let accounts = state.db.list_provider_accounts().await?;
    let directory = weights_dir(state).to_owned();
    let assessed = state
        .db
        .analytics
        .read(move |conn| {
            let weights = Weights::load(&directory);
            read_capped_accounts(conn, &weights, Utc::now())
        })
        .await?;
    let mut assessed: HashMap<String, AccountCaps> = assessed
        .into_iter()
        .map(|account| (account.account_id.clone(), account))
        .collect();
    // Only this database's accounts: an account without caps is cleared.
    for account in accounts {
        let stopped = assessed
            .remove(&account.id)
            .map(|account| account.stopped())
            .unwrap_or_default();
        replace_stopped(&account.id, stopped);
    }
    Ok(())
}

/// Routes under `/admin/api`. `routes.rs` merges them in before the admin
/// login check, so they are protected like the rest.
pub fn admin_routes() -> Router<AppState> {
    Router::new()
        .route("/key-account-caps", get(get_key_account_caps))
        .route(
            "/key-account-caps/{account_id}/{api_key_id}",
            put(put_key_account_cap).delete(delete_key_account_cap),
        )
}

/// An API key to choose from when adding a cap.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapKey {
    pub id: String,
    pub name: String,
    pub is_active: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyAccountCapsResponse {
    #[serde(flatten)]
    pub account: AccountCaps,
    /// Every API key.
    pub keys: Vec<CapKey>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct KeyAccountCapsQuery {
    pub account: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PutKeyAccountCapRequest {
    /// Share of the account's weekly quota, in percent: above 0, at most 100.
    pub max_percent: f64,
    /// Whether the cap applies; it is kept either way. Defaults to true.
    #[serde(default = "applies_by_default")]
    pub enabled: bool,
}

fn applies_by_default() -> bool {
    true
}

/// The account's caps as they stand now. The stop list is updated from the
/// same reading, so the page shows what route selection applies.
async fn account_caps(
    state: &AppState,
    account_id: String,
) -> Result<Json<KeyAccountCapsResponse>, AppError> {
    state.db.ensure_key_quota_tables().await?;
    let directory = weights_dir(state).to_owned();
    let mut account = state
        .db
        .analytics
        .read(move |conn| {
            let weights = Weights::load(&directory);
            let caps = Db::read_key_account_caps(conn, Some(&account_id))?;
            read_account(conn, &account_id, &caps, &weights, Utc::now())
        })
        .await?;
    replace_stopped(&account.account_id, account.stopped());
    let keys = state.db.list_api_keys().await?;
    let names: HashMap<&str, &str> = keys
        .iter()
        .map(|key| (key.id.as_str(), key.name.as_str()))
        .collect();
    for cap in &mut account.caps {
        cap.name = names
            .get(cap.api_key_id.as_str())
            .map(|name| (*name).to_owned());
    }
    Ok(Json(KeyAccountCapsResponse {
        account,
        keys: keys
            .into_iter()
            .map(|key| CapKey {
                id: key.id,
                name: key.name,
                is_active: key.is_active,
            })
            .collect(),
    }))
}

/// `GET /admin/api/key-account-caps?account={id}`
///
/// Reads local data only; it never queries upstream.
pub async fn get_key_account_caps(
    State(state): State<AppState>,
    Query(query): Query<KeyAccountCapsQuery>,
) -> Result<Json<KeyAccountCapsResponse>, AppError> {
    require_codex_subscription(&state, &query.account).await?;
    account_caps(&state, query.account).await
}

/// `PUT /admin/api/key-account-caps/{accountId}/{apiKeyId}`
///
/// Sets the key's cap on the account and applies it at once. Answers with the
/// account's caps.
pub async fn put_key_account_cap(
    State(state): State<AppState>,
    Path((account_id, api_key_id)): Path<(String, String)>,
    Json(request): Json<PutKeyAccountCapRequest>,
) -> Result<Json<KeyAccountCapsResponse>, AppError> {
    // Written so that NaN fails too.
    if !(request.max_percent > 0.0 && request.max_percent <= 100.0) {
        return Err(AppError::BadRequest(
            "maxPercent must be above 0 and at most 100".into(),
        ));
    }
    require_codex_subscription(&state, &account_id).await?;
    if state.db.get_api_key(&api_key_id).await?.is_none() {
        return Err(AppError::NotFound("API key not found".into()));
    }
    state.db.ensure_key_quota_tables().await?;
    state
        .db
        .put_key_account_cap(
            &api_key_id,
            &account_id,
            request.max_percent,
            request.enabled,
            Utc::now(),
        )
        .await?;
    tracing::info!(
        account_id = account_id.as_str(),
        api_key_id = api_key_id.as_str(),
        max_percent = request.max_percent,
        enabled = request.enabled,
        "API key cap on a Codex account set"
    );
    account_caps(&state, account_id).await
}

/// `DELETE /admin/api/key-account-caps/{accountId}/{apiKeyId}`
///
/// Removes the cap, including one of a key or account deleted since. Answers
/// with the account's caps.
pub async fn delete_key_account_cap(
    State(state): State<AppState>,
    Path((account_id, api_key_id)): Path<(String, String)>,
) -> Result<Json<KeyAccountCapsResponse>, AppError> {
    state.db.ensure_key_quota_tables().await?;
    if !state
        .db
        .delete_key_account_cap(&api_key_id, &account_id)
        .await?
    {
        return Err(AppError::NotFound("cap not found".into()));
    }
    tracing::info!(
        account_id = account_id.as_str(),
        api_key_id = api_key_id.as_str(),
        "API key cap on a Codex account removed"
    );
    account_caps(&state, account_id).await
}

#[cfg(test)]
mod tests;
