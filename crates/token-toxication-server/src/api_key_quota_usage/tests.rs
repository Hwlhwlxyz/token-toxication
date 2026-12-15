use std::path::Path;

use serde_json::json;

use super::*;

/// No weights file is ever placed here, so the built-in values apply.
const NO_WEIGHTS_FILE: &str = "no-such-directory";

/// Reset time of the cycle under test, so the cycle started before `at(0)`.
const RESET: i64 = 500_000;

fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000 + seconds, 0).expect("test timestamp")
}

fn sample(seconds: i64, used: f64) -> WeeklySample {
    WeeklySample {
        started_at: at(seconds),
        finished_at: at(seconds + 1),
        used,
        reset_at: at(RESET),
    }
}

/// An attempt that ran, with (uncached input, cached input, output) tokens, on
/// a model without an entry: the fallback rates are 50, 2.5 and 250.
fn attempt(key: &str, start: i64, end: i64, tokens: (u64, u64, u64)) -> Attempt {
    attempt_on("some-model", None, key, start, end, tokens)
}

fn attempt_on(
    model: &str,
    tier: Option<&str>,
    key: &str,
    start: i64,
    end: i64,
    tokens: (u64, u64, u64),
) -> Attempt {
    let weights = Weights::built_in();
    Attempt {
        api_key_id: key.into(),
        started_at: at(start),
        finished_at: at(end),
        uncached_input_tokens: tokens.0,
        cached_input_tokens: tokens.1,
        output_tokens: tokens.2,
        model: model.into(),
        cost: weights.cost(model, tier, tokens),
        priced: weights.prices(model),
        ran: true,
    }
}

fn points(usage: &CycleUsage, key: &str) -> f64 {
    usage
        .keys
        .iter()
        .find(|usage| usage.api_key_id == key)
        .map_or(0.0, |usage| usage.points)
}

fn close(left: f64, right: f64) -> bool {
    (left - right).abs() < 1e-9
}

#[test]
fn no_samples_means_no_cycle() {
    assert!(attribute(&[], &[attempt("a", 0, 10, (1, 0, 0))], None).is_none());
}

#[test]
fn a_key_alone_between_two_quiet_samples_gets_the_whole_rise() {
    let usage = attribute(
        &[sample(0, 10.0), sample(300, 14.0)],
        &[attempt("a", 100, 200, (1000, 0, 50))],
        None,
    )
    .expect("cycle");
    assert!(close(points(&usage, "a"), 4.0));
    // Nothing ran before the first sample, so its ten points are external.
    assert!(close(usage.external_points, 10.0));
    assert_eq!(usage.pending_points, 0.0);
    assert_eq!(usage.used_percent, 14.0);
    assert_eq!(usage.cycle_reset_at, at(RESET));
    assert_eq!(usage.cycle_started_at, at(RESET - WEEK_SECONDS));
    assert_eq!(usage.keys[0].requests, 1);
    assert_eq!(usage.keys[0].provisional_points, 0.0);
}

#[test]
fn overlapping_keys_share_a_rise_by_estimated_cost() {
    let usage = attribute(
        &[sample(0, 0.0), sample(300, 8.0)],
        &[
            attempt("uncached", 100, 200, (1000, 0, 0)),
            attempt("cached", 110, 190, (0, 20_000, 0)),
            attempt("output", 120, 210, (0, 0, 400)),
        ],
        None,
    )
    .expect("cycle");
    assert!(close(points(&usage, "uncached"), 2.0));
    assert!(close(points(&usage, "cached"), 2.0));
    assert!(close(points(&usage, "output"), 4.0));
    assert_eq!(usage.keys[0].api_key_id, "output");
    assert_eq!(usage.external_points, 0.0);
}

#[test]
fn keys_on_different_models_share_a_rise_by_the_price_of_each_model() {
    // The same tokens cost 100 times more on gpt-6-astra than on gpt-6-luna.
    let usage = attribute(
        &[sample(0, 0.0), sample(300, 10.1)],
        &[
            attempt_on("gpt-6-astra", None, "dear", 100, 200, (1000, 0, 100)),
            attempt_on("gpt-6-luna", None, "cheap", 110, 190, (1000, 0, 100)),
        ],
        None,
    )
    .expect("cycle");
    assert!(close(points(&usage, "dear"), 10.0));
    assert!(close(points(&usage, "cheap"), 0.1));
    assert!(usage.unpriced_models.is_empty());
}

#[test]
fn a_service_tier_multiplies_the_cost_and_a_model_can_set_its_own_multiplier() {
    let weights = Weights::built_in();
    let tokens = (1_000_000, 0, 0);
    assert!(close(weights.cost("gpt-6.1-sol", None, tokens), 50e6));
    assert!(close(
        weights.cost("gpt-6.1-sol", Some("default"), tokens),
        50e6
    ));
    assert!(close(
        weights.cost("gpt-6.1-sol", Some("priority"), tokens),
        125e6
    ));
    // gpt-6.2-sol lists its own multiplier of 2.
    assert!(close(
        weights.cost("gpt-6.2-sol", Some("priority"), tokens),
        100e6
    ));
}

#[test]
fn a_model_without_an_entry_uses_the_fallback_rates_and_is_reported() {
    let weights = Weights::built_in();
    assert!(!weights.prices("brand-new-model"));
    assert!(close(
        weights.cost("brand-new-model", None, (1000, 1000, 1000)),
        50_000.0 + 2_500.0 + 250_000.0
    ));
    // A dated snapshot uses the entry of its model, and the longest match wins.
    assert!(weights.prices("gpt-6.2-sol-2026-11-01"));
    assert!(!weights.prices("gpt-6.2-solar"));
    assert!(close(
        weights.cost("gpt-6-astra-2026-09-01", None, (1000, 0, 0)),
        250_000.0
    ));

    let usage = attribute(
        &[sample(0, 0.0), sample(300, 1.0)],
        &[
            attempt_on("gpt-6-sol", None, "a", 100, 200, (100, 0, 0)),
            attempt_on("zeta", None, "a", 100, 200, (100, 0, 0)),
            attempt_on("alpha", None, "a", 100, 200, (100, 0, 0)),
            attempt_on("zeta", None, "a", 100, 200, (100, 0, 0)),
        ],
        None,
    )
    .expect("cycle");
    assert_eq!(usage.unpriced_models, ["alpha", "zeta"]);
}

#[test]
fn an_unusable_weights_file_is_rejected_and_a_missing_one_means_the_built_in_values() {
    assert!(Weights::parse("not json").is_err());
    assert!(Weights::parse(r#"{"models": {}}"#).is_err());
    let negative = r#"{"fallback": {"input": -1, "cachedInput": 0, "output": 1}}"#;
    assert!(Weights::parse(negative).is_err());
    let zero_tier = r#"{"fallback": {"input": 1, "cachedInput": 0, "output": 1},
                        "tiers": {"priority": 0}}"#;
    assert!(Weights::parse(zero_tier).is_err());

    let custom = r#"{"fallback": {"input": 1, "cachedInput": 0.5, "output": 2},
                     "models": {"m": {"input": 10, "cachedInput": 0, "output": 0,
                                      "tiers": {"fast": 3}}}}"#;
    let custom = Weights::parse(custom).expect("custom weights");
    assert!(close(custom.cost("m", Some("fast"), (2, 9, 9)), 60.0));
    assert!(close(custom.cost("other", Some("fast"), (2, 2, 2)), 7.0));

    let missing = Weights::load(Path::new(NO_WEIGHTS_FILE));
    assert!(missing.prices("gpt-5.6-sol"));
}

#[test]
fn a_weights_file_beside_the_database_replaces_the_built_in_values() {
    let dir = std::env::temp_dir().join(format!("tt-key-quota-weights-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create test directory");
    let file = dir.join(weights::FILE_NAME);

    let custom = r#"{"fallback": {"input": 1, "cachedInput": 1, "output": 1},
                     "models": {"only-here": {"input": 7, "cachedInput": 0, "output": 0}}}"#;
    std::fs::write(&file, custom).expect("write weights file");
    let loaded = Weights::load(&dir);
    assert!(loaded.prices("only-here"));
    assert!(!loaded.prices("gpt-5.6-sol"));

    // An unusable file falls back to the built-in values rather than failing.
    std::fs::write(&file, "{").expect("write broken weights file");
    assert!(Weights::load(&dir).prices("gpt-5.6-sol"));

    std::fs::remove_dir_all(&dir).expect("remove test directory");
}

#[test]
fn a_rise_while_the_relay_was_idle_is_external_use() {
    let usage = attribute(
        &[sample(0, 0.0), sample(300, 2.0), sample(600, 5.0)],
        &[attempt("a", 100, 200, (100, 0, 0))],
        None,
    )
    .expect("cycle");
    assert!(close(points(&usage, "a"), 2.0));
    assert!(close(usage.external_points, 3.0));
}

#[test]
fn failed_attempts_explain_nothing_but_attempts_without_usage_share_by_count() {
    let mut bounced = attempt("bounced", 100, 101, (0, 0, 0));
    bounced.ran = false;
    let usage = attribute(
        &[sample(0, 0.0), sample(300, 6.0)],
        std::slice::from_ref(&bounced),
        None,
    )
    .expect("cycle");
    assert_eq!(points(&usage, "bounced"), 0.0);
    assert!(close(usage.external_points, 6.0));
    assert_eq!(usage.keys[0].requests, 1);

    let usage = attribute(
        &[sample(0, 0.0), sample(300, 6.0)],
        &[
            bounced,
            attempt("a", 100, 200, (0, 0, 0)),
            attempt("a", 110, 200, (0, 0, 0)),
            attempt("b", 120, 200, (0, 0, 0)),
        ],
        None,
    )
    .expect("cycle");
    assert!(close(points(&usage, "a"), 4.0));
    assert!(close(points(&usage, "b"), 2.0));
    assert_eq!(usage.external_points, 0.0);
}

#[test]
fn samples_during_or_just_after_a_request_are_not_boundaries() {
    // Upstream lags: the sample 10s after the request still misses two points.
    // Splitting there would report them as external use.
    let usage = attribute(
        &[
            sample(0, 10.0),
            sample(150, 11.0),
            sample(210, 11.0),
            sample(300, 13.0),
        ],
        &[attempt("a", 100, 200, (100, 0, 0))],
        None,
    )
    .expect("cycle");
    assert!(close(points(&usage, "a"), 3.0));
    assert!(close(usage.external_points, 10.0));
}

#[test]
fn the_span_after_the_last_quiet_sample_is_provisional() {
    let usage = attribute(
        &[sample(0, 10.0), sample(210, 12.0)],
        &[attempt("a", 100, 200, (100, 0, 0))],
        None,
    )
    .expect("cycle");
    assert!(close(points(&usage, "a"), 2.0));
    assert!(close(usage.keys[0].provisional_points, 2.0));
    assert_eq!(usage.pending_points, 0.0);
}

#[test]
fn a_rise_during_a_running_request_is_pending_rather_than_external() {
    let samples = [sample(0, 10.0), sample(150, 12.0)];
    let usage = attribute(&samples, &[], Some(at(100))).expect("cycle");
    assert!(close(usage.pending_points, 2.0));
    assert!(close(usage.external_points, 10.0));

    // The request has finished, but no sample has been taken since.
    let finished = [attempt("a", 100, 400, (100, 0, 0))];
    let usage = attribute(&samples, &finished, None).expect("cycle");
    assert!(close(usage.pending_points, 2.0));

    // The next quiet sample gives the whole rise to the key.
    let later = [samples[0].clone(), samples[1].clone(), sample(500, 13.0)];
    let usage = attribute(&later, &finished, None).expect("cycle");
    assert!(close(points(&usage, "a"), 3.0));
    assert_eq!(usage.pending_points, 0.0);
}

#[test]
fn reset_jitter_stays_in_one_cycle_and_a_new_cycle_starts_from_zero() {
    let mut old = sample(-2000, 90.0);
    old.reset_at = at(RESET - WEEK_SECONDS);
    let mut jittered = sample(300, 3.0);
    jittered.reset_at = at(RESET + 40);
    let cycle_start = RESET - WEEK_SECONDS;
    let usage = attribute(
        &[old, sample(0, 1.0), jittered],
        &[
            // Finished before the current cycle started.
            attempt("old", cycle_start - 500, cycle_start - 400, (900, 0, 0)),
            attempt("a", -200, -100, (100, 0, 0)),
            attempt("b", 100, 200, (100, 0, 0)),
        ],
        None,
    )
    .expect("cycle");
    assert_eq!(usage.cycle_reset_at, at(RESET + 40));
    assert!(close(points(&usage, "a"), 1.0));
    assert!(close(points(&usage, "b"), 2.0));
    assert_eq!(usage.keys.len(), 2);
    assert_eq!(usage.external_points, 0.0);
}

#[test]
fn an_early_reset_does_not_charge_the_new_cycle_for_earlier_requests() {
    // The old cycle was due to end later; upstream reset it early.
    let mut old = sample(-300, 90.0);
    old.reset_at = at(100_000);
    let usage = attribute(
        &[old, sample(0, 2.0)],
        &[
            attempt("before", -500, -400, (900_000, 0, 0)),
            attempt("after", -200, -100, (100, 0, 0)),
        ],
        None,
    )
    .expect("cycle");
    assert_eq!(usage.cycle_started_at, at(-300));
    assert!(close(points(&usage, "after"), 2.0));
    assert_eq!(usage.keys.len(), 1);
}

#[test]
fn a_reset_time_that_moves_without_a_drop_stays_in_the_same_cycle() {
    let mut moved = sample(300, 42.0);
    moved.reset_at = at(RESET + 3600);
    let usage = attribute(
        &[sample(0, 40.0), moved],
        &[
            attempt("a", -200, -100, (100, 0, 0)),
            attempt("b", 100, 200, (100, 0, 0)),
        ],
        None,
    )
    .expect("cycle");
    assert!(close(points(&usage, "a"), 40.0));
    assert!(close(points(&usage, "b"), 2.0));
}

#[test]
fn a_reset_time_that_moves_far_later_keeps_the_earlier_requests_of_the_cycle() {
    // A week before the moved reset time is after the first sample.
    let mut moved = sample(300, 42.0);
    moved.reset_at = at(WEEK_SECONDS + 250);
    let usage = attribute(
        &[sample(0, 40.0), moved],
        &[
            attempt("a", -200, -100, (100, 0, 0)),
            attempt("b", 100, 200, (100, 0, 0)),
        ],
        None,
    )
    .expect("cycle");
    assert!(close(points(&usage, "a"), 40.0));
    assert!(close(points(&usage, "b"), 2.0));
    assert!(close(usage.external_points, 0.0));
}

#[test]
fn a_window_that_rolls_over_without_a_visible_drop_starts_a_new_cycle() {
    // The old cycle ended at 1% and the new one already reached 1%.
    let mut before = sample(0, 1.0);
    before.reset_at = at(100);
    let mut after = sample(300, 1.0);
    after.reset_at = at(100 + WEEK_SECONDS);
    let usage = attribute(
        &[before, after],
        &[
            attempt("old", -200, -100, (100, 0, 0)),
            attempt("new", 150, 250, (100, 0, 0)),
        ],
        None,
    )
    .expect("cycle");
    assert_eq!(usage.cycle_started_at, at(100));
    assert!(close(points(&usage, "old"), 0.0));
    assert!(close(points(&usage, "new"), 1.0));
}

#[test]
fn an_unused_window_with_a_floating_reset_time_starts_at_first_use() {
    // At 0% upstream reports "a week from now" on every sample.
    let floating = |seconds: i64| WeeklySample {
        reset_at: at(seconds + WEEK_SECONDS),
        ..sample(seconds, 0.0)
    };
    let mut first_use = sample(600, 1.0);
    first_use.reset_at = at(400 + WEEK_SECONDS);
    let usage = attribute(
        &[floating(-240), floating(0), floating(240), first_use],
        &[
            attempt("earlier", 50, 60, (0, 0, 0)),
            attempt("a", 400, 500, (100, 0, 0)),
        ],
        None,
    )
    .expect("cycle");
    assert_eq!(usage.cycle_started_at, at(400));
    assert!(close(points(&usage, "a"), 1.0));
    assert_eq!(usage.external_points, 0.0);
}

#[test]
fn a_drop_inside_a_cycle_counts_as_zero_and_later_rises_still_count() {
    let usage = attribute(
        &[sample(0, 20.0), sample(300, 18.0), sample(900, 21.0)],
        &[
            attempt("a", 100, 200, (100, 0, 0)),
            attempt("b", 400, 500, (100, 0, 0)),
        ],
        None,
    )
    .expect("cycle");
    assert_eq!(points(&usage, "a"), 0.0);
    assert!(close(points(&usage, "b"), 3.0));
}

#[tokio::test]
async fn reads_samples_stored_by_capacity_sampling_and_attempts_from_request_logs() {
    // Goes through the real write paths, so a change to the stored sample
    // payload or to `request_logs` fails here rather than in production.
    let db = Db::open(Path::new(":memory:")).await.expect("open db");
    let quota = |used: f64| {
        serde_json::from_value(json!({
            "accountId": "account-a", "authMode": "codex-device-oauth",
            "endpoint": "https://example.test/usage", "planType": "plus",
            "limits": [
                {"limitId": "codex", "displayName": "Codex",
                 "primaryWindow": {"usedPercent": 50.0, "limitWindowSeconds": 18000, "resetAt": at(9000)},
                 "secondaryWindow": {"usedPercent": used, "limitWindowSeconds": WEEK_SECONDS, "resetAt": at(RESET)}},
                {"limitId": "special", "displayName": "Special",
                 "primaryWindow": {"usedPercent": 99.0, "limitWindowSeconds": WEEK_SECONDS, "resetAt": at(RESET)}}
            ]
        }))
        .expect("quota fixture")
    };
    let log =
        |id: &str, key: &str, account: &str, end: i64, output: u64| -> crate::models::RequestLog {
            serde_json::from_value(json!({
            "id": id, "apiKeyId": key, "providerAccountId": account, "method": "POST",
            "path": "/responses", "statusCode": 200, "latencyMs": 60_000, "inputTokens": 1000,
            "cachedInputTokens": 1000, "outputTokens": output, "costUsd": 0.0, "createdAt": at(end)
        }))
        .expect("request log fixture")
        };
    // The second attempt names its upstream model and service tier.
    let mut priority = log("2", "key-b", "account-a", 300, 200);
    priority.model = Some("client-alias".into());
    priority.upstream_model = Some("gpt-5.6-sol".into());
    priority.request_summary = Some(
        serde_json::from_value(json!({
            "usageComplete": true, "attemptStartedAt": at(240), "serviceTier": "priority",
            "topLevelKeys": [], "bodyBytes": 0, "stream": true, "strippedParams": []
        }))
        .expect("request summary fixture"),
    );
    for (seconds, used) in [(0, 10.0), (600, 16.0)] {
        db.record_capacity_sample(&quota(used), at(seconds), at(seconds + 1), true, at(0))
            .await
            .expect("record sample");
    }
    for entry in [
        log("1", "key-a", "account-a", 200, 100),
        priority,
        log("3", "key-b", "other-account", 300, 900),
    ] {
        db.insert_request_log(entry).await.expect("insert log");
    }

    let usage = account_usage(&db, "account-a", at(700), None, Path::new(NO_WEIGHTS_FILE))
        .await
        .expect("read usage")
        .expect("cycle");
    assert_eq!(usage.used_percent, 16.0);
    assert_eq!(usage.cycle_reset_at, at(RESET));
    // key-a, model unknown: 1000 cached at 2.5 and 100 output at 250.
    // key-b, gpt-5.6-sol at priority: (1000 at 12.5 and 200 at 750) times 2.5.
    let (cost_a, cost_b) = (27_500.0, 406_250.0);
    assert!(close(
        points(&usage, "key-a"),
        6.0 * cost_a / (cost_a + cost_b)
    ));
    assert!(close(
        points(&usage, "key-b"),
        6.0 * cost_b / (cost_a + cost_b)
    ));
    assert_eq!(usage.unpriced_models, ["unknown"]);
    assert_eq!(usage.keys[0].api_key_id, "key-b");
    assert_eq!(usage.keys[0].cached_input_tokens, 1000);
    assert_eq!(usage.keys[0].uncached_input_tokens, 0);
    assert!(close(usage.external_points, 10.0));

    let none = account_usage(
        &db,
        "other-account",
        at(700),
        None,
        Path::new(NO_WEIGHTS_FILE),
    )
    .await
    .expect("read usage");
    assert!(none.is_none());
}
