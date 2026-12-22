//! The fork's own tables for per-key quota usage by cycle.
//!
//! This file is a child module of `db` so it can use the write connection. It
//! creates its tables itself and alters no table but its own.
//!
//! The tables hold facts only: each span's rise and what each key sent in it,
//! by model and service tier. Percentages are not stored. A reader works them
//! out with the weights then in force, so the weights can change at any time.
//! A key's id is not a foreign key: the history outlives the key.
//!
//! `api_key_account_caps` holds the per-key caps that `caps.rs` applies. Its
//! ids are not foreign keys either: a cap of a deleted key or account is
//! ignored and can still be removed.

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};

use super::Db;
use crate::api_key_quota_usage::{Cycle, Span, SpanPart, caps::KeyAccountCap};

/// Columns added to `api_key_quota_cycles` after it was first released, with
/// what a table created before them gets.
const ADDED_CYCLE_COLUMNS: [(&str, &str); 2] = [
    ("ended", "INTEGER NOT NULL DEFAULT 0"),
    ("start_percent", "REAL NOT NULL DEFAULT 0"),
];

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS api_key_quota_cycles (
        account_id TEXT NOT NULL,
        -- started_at of the cycle's first sample, in milliseconds
        cycle_id INTEGER NOT NULL,
        started_at TEXT NOT NULL,
        reset_at TEXT NOT NULL,
        observed_at TEXT NOT NULL,
        used_percent REAL NOT NULL,
        closed INTEGER NOT NULL,
        updated_at TEXT NOT NULL,
        -- a later cycle has begun; set by every closed cycle too
        ended INTEGER NOT NULL DEFAULT 0,
        -- used percentage when the cycle began; above 0 when quota came back
        -- part-way through a window
        start_percent REAL NOT NULL DEFAULT 0,
        PRIMARY KEY(account_id, cycle_id)
    );
    CREATE TABLE IF NOT EXISTS api_key_quota_spans (
        account_id TEXT NOT NULL,
        cycle_id INTEGER NOT NULL,
        -- position within the cycle, oldest first
        seq INTEGER NOT NULL,
        started_at TEXT NOT NULL,
        ended_at TEXT NOT NULL,
        -- percentage points the account's weekly usage rose over the span
        rise REAL NOT NULL,
        provisional INTEGER NOT NULL,
        PRIMARY KEY(account_id, cycle_id, seq)
    );
    CREATE TABLE IF NOT EXISTS api_key_quota_span_usage (
        account_id TEXT NOT NULL,
        cycle_id INTEGER NOT NULL,
        seq INTEGER NOT NULL,
        api_key_id TEXT NOT NULL,
        model TEXT NOT NULL,
        service_tier TEXT NOT NULL,
        requests INTEGER NOT NULL,
        -- requests the upstream accepted
        ran_requests INTEGER NOT NULL,
        uncached_input_tokens INTEGER NOT NULL,
        cached_input_tokens INTEGER NOT NULL,
        output_tokens INTEGER NOT NULL,
        PRIMARY KEY(account_id, cycle_id, seq, api_key_id, model, service_tier)
    );
    CREATE TABLE IF NOT EXISTS api_key_account_caps (
        api_key_id TEXT NOT NULL,
        provider_account_id TEXT NOT NULL,
        -- share of the account's weekly quota the key may use, 0 < x <= 100
        max_percent REAL NOT NULL,
        -- 0 keeps the cap without applying it
        enabled INTEGER NOT NULL,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        PRIMARY KEY(api_key_id, provider_account_id)
    );";

impl Db {
    pub(crate) async fn ensure_key_quota_tables(&self) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().await;
        conn.execute_batch(SCHEMA)?;
        // A table created before a column existed gets it here. Its open
        // cycles learn their value at the recorder's next pass.
        for (column, definition) in ADDED_CYCLE_COLUMNS {
            let present: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('api_key_quota_cycles')
                               WHERE name = ?1)",
                [column],
                |row| row.get(0),
            )?;
            if !present {
                conn.execute(
                    &format!("ALTER TABLE api_key_quota_cycles ADD COLUMN {column} {definition}"),
                    [],
                )?;
            }
        }
        Ok(())
    }

    /// Replaces the stored rows of `cycle`. A cycle stored as closed is final:
    /// it is left alone and `false` is returned. So is a new cycle that ends
    /// no later than an earlier closed one: it is a piece of that cycle, cut
    /// off by a rule that came after it closed.
    pub(crate) async fn store_key_quota_cycle(
        &self,
        account_id: &str,
        cycle: &Cycle,
        closed: bool,
        now: DateTime<Utc>,
    ) -> Result<bool, rusqlite::Error> {
        let cycle_id = cycle.first_sample_at.timestamp_millis();
        let mut conn = self.conn.lock().await;
        let tx = conn.transaction()?;
        let stored_closed: Option<bool> = tx
            .query_row(
                "SELECT closed FROM api_key_quota_cycles WHERE account_id = ?1 AND cycle_id = ?2",
                params![account_id, cycle_id],
                |row| row.get(0),
            )
            .optional()?;
        if stored_closed == Some(true) {
            return Ok(false);
        }
        if stored_closed.is_none() {
            let closed_before: Option<String> = tx
                .query_row(
                    "SELECT observed_at FROM api_key_quota_cycles
                     WHERE account_id = ?1 AND cycle_id < ?2 AND closed = 1
                     ORDER BY cycle_id DESC LIMIT 1",
                    params![account_id, cycle_id],
                    |row| row.get(0),
                )
                .optional()?;
            if closed_before
                .and_then(time)
                .is_some_and(|observed_at| observed_at >= cycle.observed_at)
            {
                return Ok(false);
            }
        }
        tx.execute(
            "INSERT INTO api_key_quota_cycles
                 (account_id, cycle_id, started_at, reset_at, observed_at, used_percent, closed,
                  updated_at, ended, start_percent)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(account_id, cycle_id) DO UPDATE SET
                 started_at = excluded.started_at, reset_at = excluded.reset_at,
                 observed_at = excluded.observed_at, used_percent = excluded.used_percent,
                 closed = excluded.closed, updated_at = excluded.updated_at,
                 ended = excluded.ended, start_percent = excluded.start_percent",
            params![
                account_id,
                cycle_id,
                cycle.started_at.to_rfc3339(),
                cycle.reset_at.to_rfc3339(),
                cycle.observed_at.to_rfc3339(),
                cycle.used_percent,
                closed,
                now.to_rfc3339(),
                cycle.ended || closed,
                cycle.start_percent,
            ],
        )?;
        for table in ["api_key_quota_spans", "api_key_quota_span_usage"] {
            tx.execute(
                &format!("DELETE FROM {table} WHERE account_id = ?1 AND cycle_id = ?2"),
                params![account_id, cycle_id],
            )?;
        }
        {
            let mut insert_span = tx.prepare(
                "INSERT INTO api_key_quota_spans
                     (account_id, cycle_id, seq, started_at, ended_at, rise, provisional)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            let mut insert_part = tx.prepare(
                "INSERT INTO api_key_quota_span_usage
                     (account_id, cycle_id, seq, api_key_id, model, service_tier, requests,
                      ran_requests, uncached_input_tokens, cached_input_tokens, output_tokens)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?;
            for (seq, span) in cycle.spans.iter().enumerate() {
                insert_span.execute(params![
                    account_id,
                    cycle_id,
                    seq,
                    span.started_at.to_rfc3339(),
                    span.ended_at.to_rfc3339(),
                    span.rise,
                    span.provisional,
                ])?;
                for part in &span.parts {
                    insert_part.execute(params![
                        account_id,
                        cycle_id,
                        seq,
                        part.api_key_id,
                        part.model,
                        part.tier,
                        part.requests,
                        part.ran,
                        part.uncached_input_tokens,
                        part.cached_input_tokens,
                        part.output_tokens,
                    ])?;
                }
            }
        }
        tx.commit()?;
        Ok(true)
    }

    /// The account's stored cycles, newest first, each with whether it is
    /// closed. Takes any connection so the caller can read through the
    /// analytics reader.
    pub(crate) fn read_key_quota_cycles(
        conn: &Connection,
        account_id: &str,
        limit: u32,
    ) -> Result<Vec<(Cycle, bool)>, rusqlite::Error> {
        let mut cycles = Vec::new();
        let mut stmt = conn.prepare(
            "SELECT cycle_id, started_at, reset_at, observed_at, used_percent, closed, ended,
                    start_percent
             FROM api_key_quota_cycles WHERE account_id = ?1
             ORDER BY cycle_id DESC LIMIT ?2",
        )?;
        let mut rows = stmt.query(params![account_id, limit])?;
        while let Some(row) = rows.next()? {
            let cycle_id: i64 = row.get(0)?;
            let closed: bool = row.get(5)?;
            // Rows closed before `ended` existed carry 0 there.
            let ended = closed || row.get::<_, bool>(6)?;
            let (Some(first_sample_at), Some(started_at), Some(reset_at), Some(observed_at)) = (
                DateTime::from_timestamp_millis(cycle_id),
                time(row.get(1)?),
                time(row.get(2)?),
                time(row.get(3)?),
            ) else {
                continue;
            };
            cycles.push((
                Cycle {
                    first_sample_at,
                    ended,
                    complete: true,
                    started_at,
                    reset_at,
                    observed_at,
                    used_percent: row.get(4)?,
                    start_percent: row.get(7)?,
                    spans: read_spans(conn, account_id, cycle_id)?,
                },
                closed,
            ));
        }
        Ok(cycles)
    }

    /// Sets the key's cap on the account, keeping when it was first set.
    pub(crate) async fn put_key_account_cap(
        &self,
        api_key_id: &str,
        account_id: &str,
        max_percent: f64,
        enabled: bool,
        now: DateTime<Utc>,
    ) -> Result<(), rusqlite::Error> {
        self.conn.lock().await.execute(
            "INSERT INTO api_key_account_caps
                 (api_key_id, provider_account_id, max_percent, enabled, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)
             ON CONFLICT(api_key_id, provider_account_id) DO UPDATE SET
                 max_percent = excluded.max_percent, enabled = excluded.enabled,
                 updated_at = excluded.updated_at",
            params![
                api_key_id,
                account_id,
                max_percent,
                enabled,
                now.to_rfc3339()
            ],
        )?;
        Ok(())
    }

    /// Removes the key's cap on the account; `false` when there was none.
    pub(crate) async fn delete_key_account_cap(
        &self,
        api_key_id: &str,
        account_id: &str,
    ) -> Result<bool, rusqlite::Error> {
        let removed = self.conn.lock().await.execute(
            "DELETE FROM api_key_account_caps
             WHERE api_key_id = ?1 AND provider_account_id = ?2",
            params![api_key_id, account_id],
        )?;
        Ok(removed > 0)
    }

    /// Every cap, or only the account's, ordered by account and key. Takes any
    /// connection so the caller can read through the analytics reader.
    pub(crate) fn read_key_account_caps(
        conn: &Connection,
        account_id: Option<&str>,
    ) -> Result<Vec<KeyAccountCap>, rusqlite::Error> {
        let mut stmt = conn.prepare(
            "SELECT api_key_id, provider_account_id, max_percent, enabled, updated_at
             FROM api_key_account_caps
             WHERE ?1 IS NULL OR provider_account_id = ?1
             ORDER BY provider_account_id, api_key_id",
        )?;
        let mut rows = stmt.query(params![account_id])?;
        let mut caps = Vec::new();
        while let Some(row) = rows.next()? {
            let Some(updated_at) = time(row.get(4)?) else {
                continue;
            };
            caps.push(KeyAccountCap {
                api_key_id: row.get(0)?,
                account_id: row.get(1)?,
                max_percent: row.get(2)?,
                enabled: row.get(3)?,
                updated_at,
            });
        }
        Ok(caps)
    }
}

fn read_spans(
    conn: &Connection,
    account_id: &str,
    cycle_id: i64,
) -> Result<Vec<Span>, rusqlite::Error> {
    let mut spans = Vec::new();
    let mut seqs = Vec::new();
    let mut stmt = conn.prepare(
        "SELECT seq, started_at, ended_at, rise, provisional FROM api_key_quota_spans
         WHERE account_id = ?1 AND cycle_id = ?2 ORDER BY seq",
    )?;
    let mut rows = stmt.query(params![account_id, cycle_id])?;
    while let Some(row) = rows.next()? {
        let (Some(started_at), Some(ended_at)) = (time(row.get(1)?), time(row.get(2)?)) else {
            continue;
        };
        seqs.push(row.get::<_, i64>(0)?);
        spans.push(Span {
            started_at,
            ended_at,
            rise: row.get(3)?,
            provisional: row.get(4)?,
            parts: Vec::new(),
        });
    }
    let mut stmt = conn.prepare(
        "SELECT seq, api_key_id, model, service_tier, requests, ran_requests,
                uncached_input_tokens, cached_input_tokens, output_tokens
         FROM api_key_quota_span_usage WHERE account_id = ?1 AND cycle_id = ?2
         ORDER BY seq, api_key_id, model, service_tier",
    )?;
    let mut rows = stmt.query(params![account_id, cycle_id])?;
    while let Some(row) = rows.next()? {
        let seq: i64 = row.get(0)?;
        let Ok(index) = seqs.binary_search(&seq) else {
            continue;
        };
        spans[index].parts.push(SpanPart {
            api_key_id: row.get(1)?,
            model: row.get(2)?,
            tier: row.get(3)?,
            requests: row.get(4)?,
            ran: row.get(5)?,
            uncached_input_tokens: row.get(6)?,
            cached_input_tokens: row.get(7)?,
            output_tokens: row.get(8)?,
        });
    }
    Ok(spans)
}

fn time(value: String) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(&value)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}
