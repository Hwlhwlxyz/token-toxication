use std::path::Path;

use serde_json::json;

use super::recorder::{Pass, record_account};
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
    Attempt {
        api_key_id: key.into(),
        started_at: at(start),
        finished_at: at(end),
        uncached_input_tokens: tokens.0,
        cached_input_tokens: tokens.1,
        output_tokens: tokens.2,
        model: model.into(),
        tier: tier.unwrap_or_default().into(),
        ran: true,
    }
}

/// The current cycle's usage with the built-in weights.
fn attribute(
    samples: &[WeeklySample],
    attempts: &[Attempt],
    running_since: Option<DateTime<Utc>>,
) -> Option<CycleUsage> {
    cycles(samples, attempts, running_since, false)
        .pop()
        .map(|cycle| usage(&cycle))
}

fn usage(cycle: &Cycle) -> CycleUsage {
    summarize(cycle, &Weights::built_in())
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
fn a_keys_points_are_divided_between_the_models_and_tiers_it_used() {
    // Costs 250, 50 and 125 thousand: the rise of 8.5 divides into 5, 1 and 2.5.
    let usage = attribute(
        &[sample(0, 0.0), sample(300, 8.5)],
        &[
            attempt_on("gpt-6-sol", None, "a", 100, 200, (1000, 0, 0)),
            attempt_on("gpt-6-astra", None, "a", 110, 190, (1000, 0, 0)),
            attempt_on("gpt-6-sol", Some("priority"), "a", 120, 180, (1000, 0, 0)),
            attempt_on("gpt-6-sol", Some("priority"), "a", 130, 170, (0, 0, 0)),
        ],
        None,
    )
    .expect("cycle");
    let key = &usage.keys[0];
    assert!(close(key.points, 8.5));
    assert_eq!(key.requests, 4);
    let parts: Vec<_> = key
        .models
        .iter()
        .map(|part| {
            (
                part.model.as_str(),
                part.service_tier.as_str(),
                part.requests,
            )
        })
        .collect();
    assert_eq!(
        parts,
        [
            ("gpt-6-astra", "", 1),
            ("gpt-6-sol", "priority", 2),
            ("gpt-6-sol", "", 1)
        ]
    );
    assert!(close(key.models[0].points, 5.0));
    assert!(close(key.models[1].points, 2.5));
    assert!(close(key.models[2].points, 1.0));
    assert_eq!(key.models[1].uncached_input_tokens, 1000);
}

/// A sample whose window resets a week after `reset_from`.
fn sample_resetting(seconds: i64, used: f64, reset_from: i64) -> WeeklySample {
    WeeklySample {
        reset_at: at(reset_from + WEEK_SECONDS),
        ..sample(seconds, used)
    }
}

/// An old cycle, an unused window with a floating reset time, then first use.
fn two_cycles() -> Vec<WeeklySample> {
    vec![
        sample(0, 10.0),
        sample(300, 30.0),
        sample_resetting(600, 0.0, 600),
        sample_resetting(900, 0.0, 900),
        sample_resetting(1200, 5.0, 1000),
    ]
}

#[test]
fn an_ended_cycle_is_computed_to_its_last_sample_and_keeps_its_own_requests() {
    let found = cycles(
        &two_cycles(),
        &[
            attempt("a", 100, 200, (100, 0, 0)),
            // After the old cycle's last sample, before the reset was seen.
            attempt("late", 350, 450, (100, 0, 0)),
            attempt("b", 1000, 1100, (100, 0, 0)),
        ],
        None,
        false,
    );
    // The unused windows between the two are not cycles of their own.
    assert_eq!(found.len(), 2);

    let old = &found[0];
    assert!(old.ended && old.complete);
    assert_eq!(old.first_sample_at, at(0));
    assert_eq!(old.used_percent, 30.0);
    assert_eq!(old.observed_at, at(301));
    let old = usage(old);
    assert!(close(old.external_points, 10.0));
    assert!(close(points(&old, "a"), 20.0));
    // Its usage was never observed, but the request is the old cycle's.
    assert!(close(points(&old, "late"), 0.0));
    assert_eq!(old.keys.iter().map(|key| key.requests).sum::<u64>(), 2);
    assert_eq!(old.pending_points, 0.0);
    assert!(old.keys.iter().all(|key| key.provisional_points == 0.0));

    let current = &found[1];
    assert!(!current.ended);
    assert_eq!(current.first_sample_at, at(900));
    assert_eq!(current.started_at, at(900));
    let current = usage(current);
    assert!(close(points(&current, "b"), 5.0));
    assert_eq!(current.keys.len(), 1);
}

#[test]
fn a_cycle_is_identified_by_its_first_sample_however_far_the_samples_go() {
    let samples = two_cycles();
    let mut later = samples.clone();
    // The reset time drifts by a few seconds from sample to sample.
    later.push(sample_resetting(1500, 7.0, 1003));
    later.push(sample_resetting(1800, 9.0, 998));
    let first_samples = |samples: &[WeeklySample]| -> Vec<_> {
        cycles(samples, &[], None, false)
            .iter()
            .map(|cycle| cycle.first_sample_at)
            .collect()
    };
    assert_eq!(first_samples(&samples), [at(0), at(900)]);
    assert_eq!(first_samples(&later), [at(0), at(900)]);
    // While the window is unused, only the latest stretch is reported.
    assert_eq!(first_samples(&samples[..4]), [at(0), at(900)]);
    assert_eq!(first_samples(&samples[..3]), [at(0), at(600)]);
}

#[test]
fn requests_running_at_an_ended_cycles_last_sample_explain_its_rise_for_good() {
    let found = cycles(
        &two_cycles(),
        // Running when the sample at 300 was taken, finished before the reset.
        &[attempt("a", 250, 400, (100, 0, 0))],
        None,
        false,
    );
    let old = usage(&found[0]);
    assert!(close(old.external_points, 10.0));
    assert!(close(points(&old, "a"), 20.0));
    assert_eq!(old.keys[0].provisional_points, 0.0);
    assert_eq!(old.pending_points, 0.0);
}

#[test]
fn a_first_cycle_that_may_be_cut_short_is_marked_incomplete() {
    let found = cycles(&two_cycles(), &[], None, true);
    assert!(!found[0].complete);
    assert!(found[1].complete);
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

/// The samples of 2026-12-19, four minutes apart: upstream reset the window
/// early, then reported the old one again for eight minutes.
fn reset_with_old_window_reported_again() -> Vec<WeeklySample> {
    let old = |seconds: i64| WeeklySample {
        reset_at: at(100_000),
        ..sample(seconds, 34.0)
    };
    let floating = |seconds: i64| WeeklySample {
        reset_at: at(seconds + WEEK_SECONDS),
        ..sample(seconds, 0.0)
    };
    let new = |seconds: i64, used: f64| WeeklySample {
        reset_at: at(1460 + WEEK_SECONDS),
        ..sample(seconds, used)
    };
    vec![
        old(0),
        old(240),
        floating(480),
        old(720),
        old(960),
        floating(1200),
        floating(1440),
        new(1500, 0.0),
        new(1680, 1.0),
        new(1920, 2.0),
    ]
}

#[test]
fn an_old_window_reported_again_around_a_reset_neither_splits_a_cycle_nor_counts_as_use() {
    let found = cycles(
        &reset_with_old_window_reported_again(),
        &[
            attempt("during", 500, 700, (100, 0, 0)),
            attempt("new", 1550, 1600, (100, 0, 0)),
        ],
        None,
        false,
    );
    // The old window and the new one; nothing in between.
    assert_eq!(found.len(), 2);
    let (old, new) = (&found[0], &found[1]);
    assert!(old.ended && !new.ended);
    assert_eq!((old.observed_at, old.used_percent), (at(961), 34.0));
    // A request while upstream wavered is not charged the old window's 34%.
    assert_eq!(points(&usage(old), "during"), 0.0);
    // The new window began at first use, a week before its reset time.
    assert_eq!(new.first_sample_at, at(1440));
    assert_eq!(new.started_at, at(1440));
    assert!(close(points(&usage(new), "new"), 1.0));
}

#[test]
fn the_latest_sample_decides_the_current_cycle_while_upstream_wavers() {
    let samples = reset_with_old_window_reported_again();
    // The reset is first reported: the old cycle has ended, and the new,
    // unused window is current.
    let found = cycles(&samples[..3], &[], None, false);
    let current: Vec<_> = found.iter().filter(|cycle| !cycle.ended).collect();
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].used_percent, 0.0);
    assert!(found[0].ended && found[0].used_percent == 34.0);
    // The old window is reported again: it is current again, still one cycle.
    let found = cycles(&samples[..4], &[], None, false);
    assert_eq!(found.len(), 1);
    assert!(!found[0].ended);
    assert_eq!(
        (found[0].observed_at, found[0].used_percent),
        (at(721), 34.0)
    );
}

#[test]
fn a_drop_with_the_reset_time_unchanged_starts_a_cycle_from_the_level_it_leaves() {
    // The quota grew from 80% used to 60% while the reset time stayed.
    let found = cycles(
        &[sample(0, 80.0), sample(300, 60.0), sample(900, 63.0)],
        &[
            attempt("a", 100, 200, (100, 0, 0)),
            attempt("b", 400, 500, (100, 0, 0)),
        ],
        None,
        false,
    );
    assert_eq!(found.len(), 2);
    assert!(found[0].ended);
    assert_eq!(found[1].first_sample_at, at(300));
    // The 60% the drop leaves was used before the new cycle: nobody is
    // charged for it, and only the rise after it counts.
    let usage = usage(&found[1]);
    assert_eq!(usage.used_percent, 63.0);
    assert_eq!(points(&usage, "a"), 0.0);
    assert!(close(points(&usage, "b"), 3.0));
    assert_eq!((usage.external_points, usage.pending_points), (0.0, 0.0));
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

/// A two-cycle history with priced models and only quiet samples, so what is
/// stored reads back equal to what was computed.
fn storable_cycles() -> Vec<Cycle> {
    cycles(
        &two_cycles(),
        &[
            attempt_on("gpt-6-sol", None, "key-a", 100, 200, (1000, 0, 0)),
            attempt_on(
                "gpt-6-astra",
                Some("priority"),
                "key-a",
                110,
                190,
                (1000, 0, 0),
            ),
            attempt_on("gpt-6-sol", None, "key-b", 120, 180, (3000, 500, 20)),
            attempt_on("gpt-6-sol", None, "key-b", 1000, 1100, (100, 0, 0)),
        ],
        None,
        false,
    )
}

/// How `cycle` reads back once stored: only complete cycles are stored, and a
/// closed one has ended.
fn as_stored(cycle: &Cycle, closed: bool) -> (Cycle, bool) {
    let cycle = Cycle {
        ended: cycle.ended || closed,
        complete: true,
        ..cycle.clone()
    };
    (cycle, closed)
}

async fn stored(db: &Db, account: &str) -> Vec<(Cycle, bool)> {
    let account = account.to_owned();
    db.analytics
        .read(move |conn| Db::read_key_quota_cycles(conn, &account, 10))
        .await
        .expect("read stored cycles")
}

#[tokio::test]
async fn a_stored_cycle_reads_back_as_computed_and_a_closed_one_is_never_replaced() {
    let db = Db::open(Path::new(":memory:")).await.expect("open db");
    db.ensure_key_quota_tables().await.expect("create tables");
    let found = storable_cycles();
    let (old, current) = (&found[0], &found[1]);
    for cycle in &found {
        let written = db
            .store_key_quota_cycle("account-a", cycle, false, at(2000))
            .await
            .expect("store cycle");
        assert!(written);
    }

    // Newest first.
    let read = stored(&db, "account-a").await;
    assert_eq!(read, [as_stored(current, false), as_stored(old, false)]);
    // The old cycle: a rise nothing explains, then one three parts share.
    assert_eq!(old.spans.len(), 2);
    assert_eq!(old.spans[1].parts.len(), 3);
    assert!(stored(&db, "other-account").await.is_empty());

    // Replacing removes rows the new result no longer has, and closing is final.
    let mut shrunk = old.clone();
    shrunk.spans.truncate(1);
    shrunk.used_percent = 10.0;
    assert!(
        db.store_key_quota_cycle("account-a", &shrunk, true, at(2100))
            .await
            .expect("close cycle")
    );
    assert!(
        !db.store_key_quota_cycle("account-a", old, false, at(2200))
            .await
            .expect("store over a closed cycle")
    );
    let read = stored(&db, "account-a").await;
    assert_eq!(read[1], as_stored(&shrunk, true));
}

#[tokio::test]
async fn a_stored_cycle_is_shared_out_again_with_whatever_weights_are_in_force() {
    let db = Db::open(Path::new(":memory:")).await.expect("open db");
    db.ensure_key_quota_tables().await.expect("create tables");
    let found = storable_cycles();
    db.store_key_quota_cycle("account-a", &found[0], true, at(2000))
        .await
        .expect("store cycle");
    let (old, closed) = stored(&db, "account-a").await.remove(0);
    assert!(closed);

    // Built in, the priority request on the dearer model outweighs key-b.
    let built_in = usage(&old);
    assert!(points(&built_in, "key-a") > points(&built_in, "key-b"));
    // Every token at one price: key-a sent 2000 of the 5520.
    let flat =
        r#"{"fallback": {"input": 1, "cachedInput": 1, "output": 1}, "tiers": {}, "models": {}}"#;
    let flat = summarize(&old, &Weights::parse(flat).expect("flat weights"));
    assert!(close(points(&flat, "key-a"), 20.0 * 2000.0 / 5520.0));
    assert!(close(points(&flat, "key-b"), 20.0 * 3520.0 / 5520.0));
    // The facts are the same under both: the rise, and what was sent.
    for usage in [&built_in, &flat] {
        assert!(close(usage.external_points, 10.0));
        assert!(close(
            usage.keys.iter().map(|key| key.points).sum::<f64>(),
            20.0
        ));
        let key_b = usage.keys.iter().find(|key| key.api_key_id == "key-b");
        let key_b = key_b.expect("key-b");
        assert_eq!((key_b.requests, key_b.uncached_input_tokens), (1, 3000));
        assert_eq!((key_b.cached_input_tokens, key_b.output_tokens), (500, 20));
    }
}

#[tokio::test]
async fn the_recorder_stores_each_cycle_and_closes_one_once_no_request_can_still_be_running() {
    let db = Db::open(Path::new(":memory:")).await.expect("open db");
    db.ensure_key_quota_tables().await.expect("create tables");
    let sample = |seconds: i64, used: f64, reset: DateTime<Utc>| {
        let db = db.clone();
        async move {
            let quota = serde_json::from_value(json!({
                "accountId": "account-a", "authMode": "codex-device-oauth",
                "endpoint": "https://example.test/usage", "planType": "plus",
                "limits": [{"limitId": "codex", "displayName": "Codex",
                    "primaryWindow": {"usedPercent": 1.0, "limitWindowSeconds": 18000, "resetAt": at(seconds + 9000)},
                    "secondaryWindow": {"usedPercent": used, "limitWindowSeconds": WEEK_SECONDS, "resetAt": reset}}]
            }))
            .expect("quota fixture");
            db.record_capacity_sample(&quota, at(seconds), at(seconds + 1), true, at(0))
                .await
                .expect("record sample");
        }
    };
    let log = |id: &'static str, key: &'static str, end: i64| {
        let db = db.clone();
        async move {
            let entry = serde_json::from_value(json!({
                "id": id, "apiKeyId": key, "providerAccountId": "account-a", "method": "POST",
                "path": "/responses", "statusCode": 200, "latencyMs": 60_000, "inputTokens": 1000,
                "cachedInputTokens": 0, "outputTokens": 10, "costUsd": 0.0, "createdAt": at(end),
                "upstreamModel": "gpt-6-sol"
            }))
            .expect("request log fixture");
            db.insert_request_log(entry).await.expect("insert log");
        }
    };
    // An old cycle, a reset to an unused window, then first use at 1700.
    sample(0, 10.0, at(RESET)).await;
    log("1", "key-a", 200).await;
    sample(600, 16.0, at(RESET)).await;
    sample(1200, 0.0, at(1200 + WEEK_SECONDS)).await;
    log("2", "key-b", 1750).await;
    sample(1800, 2.0, at(1700 + WEEK_SECONDS)).await;

    let pass = |now: i64| Pass {
        now: at(now),
        running_since: None,
        settle: Duration::seconds(900),
        history_days: 80,
    };
    // Too soon after the old cycle's last sample to close it.
    let written = record_account(&db, "account-a", pass(1300))
        .await
        .expect("first pass");
    assert_eq!(written, 2);
    let read = stored(&db, "account-a").await;
    assert_eq!(read.len(), 2);
    assert!(read.iter().all(|(_, closed)| !closed));
    // Not closed yet, but known to have ended: a later cycle has begun.
    assert_eq!((read[0].0.ended, read[1].0.ended), (false, true));

    let written = record_account(&db, "account-a", pass(1900))
        .await
        .expect("second pass");
    assert_eq!(written, 2);
    let read = stored(&db, "account-a").await;
    let ((current, current_closed), (old, old_closed)) = (&read[0], &read[1]);
    assert!(*old_closed && !*current_closed);
    assert_eq!(old.first_sample_at, at(0));
    assert_eq!(old.used_percent, 16.0);
    let old = usage(old);
    assert!(close(old.external_points, 10.0));
    assert!(close(points(&old, "key-a"), 6.0));
    assert_eq!(old.keys[0].models[0].model, "gpt-6-sol");
    assert_eq!(current.first_sample_at, at(1800));
    assert!(close(points(&usage(current), "key-b"), 2.0));

    // The current cycle keeps being replaced; the closed one is left alone.
    log("3", "key-a", 2300).await;
    sample(2400, 5.0, at(1702 + WEEK_SECONDS)).await;
    let written = record_account(&db, "account-a", pass(2500))
        .await
        .expect("third pass");
    assert_eq!(written, 1);
    let read = stored(&db, "account-a").await;
    assert_eq!(read.len(), 2);
    assert_eq!(read[0].0.used_percent, 5.0);
    let current = usage(&read[0].0);
    assert!(close(points(&current, "key-a"), 3.0));
    assert!(close(points(&current, "key-b"), 2.0));
}

#[tokio::test]
async fn a_pass_that_sees_only_part_of_a_cycle_leaves_its_stored_rows_alone() {
    const DAY: i64 = 86_400;
    let db = Db::open(Path::new(":memory:")).await.expect("open db");
    db.ensure_key_quota_tables().await.expect("create tables");
    let sample = |seconds: i64, used: f64, reset: DateTime<Utc>| {
        let db = db.clone();
        async move {
            let quota = serde_json::from_value(json!({
                "accountId": "account-a", "authMode": "codex-device-oauth",
                "endpoint": "https://example.test/usage", "planType": "plus",
                "limits": [{"limitId": "codex", "displayName": "Codex",
                    "primaryWindow": {"usedPercent": 1.0, "limitWindowSeconds": 18000, "resetAt": at(seconds + 9000)},
                    "secondaryWindow": {"usedPercent": used, "limitWindowSeconds": WEEK_SECONDS, "resetAt": reset}}]
            }))
            .expect("quota fixture");
            db.record_capacity_sample(&quota, at(seconds), at(seconds + 1), true, at(0))
                .await
                .expect("record sample");
        }
    };
    // The old cycle spans two days; then a reset and first use.
    sample(0, 10.0, at(RESET)).await;
    sample(2 * DAY, 16.0, at(RESET)).await;
    sample(2 * DAY + 600, 0.0, at(2 * DAY + 600 + WEEK_SECONDS)).await;
    sample(2 * DAY + 1200, 2.0, at(2 * DAY + 1100 + WEEK_SECONDS)).await;

    let pass = |history_days: i64| Pass {
        now: at(2 * DAY + 1300),
        running_since: None,
        settle: Duration::seconds(900),
        history_days,
    };
    let written = record_account(&db, "account-a", pass(80))
        .await
        .expect("full pass");
    assert_eq!(written, 2);
    let full = stored(&db, "account-a").await;
    assert_eq!(full[1].0.first_sample_at, at(0));
    assert!(close(usage(&full[1].0).external_points, 16.0));

    // One day back the old cycle starts at 16%: charging that from zero under
    // a new id would store the cycle a second time.
    let written = record_account(&db, "account-a", pass(1))
        .await
        .expect("short pass");
    assert_eq!(written, 1);
    assert_eq!(stored(&db, "account-a").await, full);
}

#[test]
fn spans_without_a_rise_are_kept_as_one_and_change_nothing_in_the_result() {
    let samples = [
        sample(0, 10.0),
        sample(300, 10.0),
        sample(600, 10.0),
        sample(900, 12.0),
        sample(1200, 12.0),
    ];
    let attempts = [
        attempt("a", 100, 200, (100, 0, 0)),
        attempt("b", 400, 500, (300, 0, 0)),
        attempt("a", 410, 490, (50, 0, 0)),
        attempt("b", 700, 800, (100, 0, 0)),
        attempt("a", 1000, 1100, (70, 0, 0)),
    ];
    let cycle = cycles(&samples, &attempts, None, false).remove(0);
    let rises: Vec<f64> = cycle.spans.iter().map(|span| span.rise).collect();
    assert_eq!(rises, [10.0, 0.0, 2.0, 0.0]);
    // The two quiet stretches before the rise are one span: a twice, b once.
    let quiet = &cycle.spans[1];
    assert_eq!((quiet.started_at, quiet.ended_at), (at(0), at(600)));
    let sent: Vec<_> = quiet
        .parts
        .iter()
        .map(|part| {
            (
                part.api_key_id.as_str(),
                part.requests,
                part.uncached_input_tokens,
            )
        })
        .collect();
    assert_eq!(sent, [("a", 2, 150), ("b", 1, 300)]);

    let usage = usage(&cycle);
    assert!(close(usage.external_points, 10.0));
    assert!(close(points(&usage, "b"), 2.0));
    assert!(close(points(&usage, "a"), 0.0));
    let key_a = usage.keys.iter().find(|key| key.api_key_id == "a");
    assert_eq!(
        key_a.map(|key| (key.requests, key.uncached_input_tokens)),
        Some((3, 220))
    );
}

#[test]
fn model_rates_count_only_settled_spans_where_one_model_and_tier_ran() {
    let mut failed = attempt_on("gpt-6-astra", None, "b", 1000, 1100, (0, 0, 0));
    failed.ran = false;
    let samples = [
        sample(0, 0.0),
        sample(300, 2.0),
        sample(600, 5.0),
        sample(900, 5.0),
        sample(1200, 6.0),
        sample(1500, 7.0),
        // Taken while a request runs, and the latest: provisional.
        sample(2000, 9.0),
    ];
    let attempts = [
        attempt_on("gpt-6.1-sol", None, "a", 100, 200, (1_000_000, 0, 0)),
        // Two models in one span: left out.
        attempt_on("gpt-6.1-sol", None, "b", 400, 500, (7, 0, 0)),
        attempt_on("gpt-6-astra", None, "a", 410, 490, (7, 0, 0)),
        // No rise, but the tokens still count against the model.
        attempt_on("gpt-6.1-sol", None, "a", 700, 800, (0, 0, 1000)),
        // A failed attempt on another model does not make the span mixed.
        attempt_on("gpt-6.1-sol", None, "b", 1000, 1100, (0, 500, 0)),
        failed,
        attempt_on("gpt-6.1-sol", None, "a", 1850, 2100, (9, 0, 0)),
    ];
    let cycle = cycles(&samples, &attempts, None, false).remove(0);
    let rates = model_rates(&cycle, &Weights::built_in());
    assert_eq!(rates.len(), 1, "{rates:?}");
    let sol = &rates[0];
    assert_eq!(
        (
            sol.model.as_str(),
            sol.service_tier.as_str(),
            sol.spans,
            sol.requests
        ),
        ("gpt-6.1-sol", "", 3, 3)
    );
    // 2 + 0 + 1; the external rise and the provisional span are left out.
    assert!(close(sol.points, 3.0));
    assert_eq!(
        (
            sol.uncached_input_tokens,
            sol.cached_input_tokens,
            sol.output_tokens
        ),
        (1_000_000, 500, 1000)
    );
    // 50 + 0.0005 * 2.5 + 0.001 * 250 credits.
    assert!(close(sol.cost, 50.25125), "{}", sol.cost);
}

#[test]
fn model_rates_keep_service_tiers_apart_and_price_them_with_their_multiplier() {
    let samples = [sample(0, 0.0), sample(300, 4.0), sample(600, 5.0)];
    let attempts = [
        attempt_on(
            "gpt-6.1-sol",
            Some("priority"),
            "a",
            100,
            200,
            (1_000_000, 0, 0),
        ),
        attempt_on("gpt-6.1-sol", None, "a", 400, 500, (1_000_000, 0, 0)),
    ];
    let cycle = cycles(&samples, &attempts, None, false).remove(0);
    let rates = model_rates(&cycle, &Weights::built_in());
    let found: Vec<_> = rates
        .iter()
        .map(|rate| (rate.service_tier.as_str(), rate.points, rate.cost))
        .collect();
    // The shared priority multiplier is 2.5; largest points first.
    assert_eq!(found, [("priority", 4.0, 125.0), ("", 1.0, 50.0)]);
}

#[test]
fn model_rates_leave_out_spans_after_the_quota_is_used_up() {
    let samples = [
        sample(0, 0.0),
        sample(300, 100.0),
        sample(600, 100.0),
        sample(900, 100.0),
    ];
    let attempts = [
        attempt_on("gpt-6.1-sol", None, "a", 100, 200, (1000, 0, 0)),
        // At 100% the percentage cannot rise: these tokens are not counted.
        attempt_on("gpt-6.1-sol", None, "a", 400, 500, (5000, 0, 0)),
        attempt_on("gpt-6.1-sol", None, "a", 700, 800, (7000, 0, 0)),
    ];
    let cycle = cycles(&samples, &attempts, None, false).remove(0);
    let rates = model_rates(&cycle, &Weights::built_in());
    let found: Vec<_> = rates
        .iter()
        .map(|rate| (rate.spans, rate.points, rate.uncached_input_tokens))
        .collect();
    assert_eq!(found, [(1, 100.0, 1000)]);
}

/// A state for serving the whole app in tests. Its config comes from the
/// command-line defaults, so a new upstream setting does not break it.
pub(super) fn relay_test_state(db: Db) -> AppState {
    use std::{sync::Arc, time::Duration as StdDuration};

    #[derive(clap::Parser)]
    struct Cli {
        #[command(flatten)]
        config: crate::config::Config,
    }
    let config = <Cli as clap::Parser>::try_parse_from([
        "server",
        "--database-path",
        "no-such-directory/token-toxication.sqlite3",
        "--api-key-prefix",
        "tokentoxication-",
    ])
    .expect("parse config")
    .config;
    let client = || {
        aioduct::TokioClient::builder()
            .tls(aioduct::tls::RustlsConnector::with_webpki_roots())
            .user_agent("token-toxication-test")
            .timeout(StdDuration::from_secs(5))
            .build()
            .expect("build HTTP client")
    };
    AppState {
        config: Arc::new(config),
        db,
        http: client(),
        gemini_http: client(),
        websocket_http: crate::websocket_transport::build_client(
            StdDuration::from_secs(3),
            StdDuration::from_secs(1),
            StdDuration::from_secs(60),
        )
        .expect("build websocket client"),
        antigravity_oauth: Default::default(),
        codex_device_oauth: Default::default(),
        codex_catalog_cache: Default::default(),
        codex_client_version: Default::default(),
        relay_metrics: Default::default(),
        account_concurrency: Default::default(),
        relay_stream_idle_timeout: StdDuration::from_secs(5),
        relay_stream_max_duration: StdDuration::from_secs(900),
        shutdown: crate::server::ShutdownSignal::for_test(),
        started_at: Utc::now(),
    }
}

pub(super) async fn create_key(
    db: &Db,
    name: &str,
    secret: &str,
    expires_at: Option<DateTime<Utc>>,
) -> String {
    let request = crate::models::CreateApiKeyRequest {
        name: name.into(),
        description: String::new(),
        permissions: Vec::new(),
        rate_limit_per_minute: 0,
        concurrency_limit: 0,
        daily_cost_limit: 0.0,
        expires_at,
    };
    db.create_api_key(request, secret)
        .await
        .expect("create API key")
        .id
}

async fn create_account(db: &Db, name: &str, auth_mode: &str, is_active: bool) -> String {
    let request = crate::models::CreateProviderAccountRequest {
        name: name.into(),
        provider: "openai".into(),
        base_url: "https://example.test".into(),
        auth_mode: auth_mode.into(),
        wire_api: String::new(),
        api_key: "upstream-secret".into(),
        is_active,
        max_running_requests: 0,
    };
    db.create_provider_account(request)
        .await
        .expect("create provider account")
        .id
}

#[tokio::test]
async fn any_active_relay_key_reads_every_codex_accounts_cycles_through_the_app() {
    let db = Db::open(Path::new(":memory:")).await.expect("open db");
    db.ensure_key_quota_tables().await.expect("create tables");
    let laptop = create_key(&db, "Laptop", "tokentoxication-laptop", None).await;
    let server = create_key(&db, "Server", "tokentoxication-server", None).await;
    create_key(
        &db,
        "Expired",
        "tokentoxication-expired",
        Some(Utc::now() - chrono::Duration::hours(1)),
    )
    .await;
    let disabled = create_key(&db, "Disabled", "tokentoxication-disabled", None).await;
    db.update_api_key(
        &disabled,
        crate::models::UpdateApiKeyRequest {
            name: None,
            description: None,
            is_active: Some(false),
            permissions: None,
            rate_limit_per_minute: None,
            concurrency_limit: None,
            daily_cost_limit: None,
            expires_at: None,
        },
    )
    .await
    .expect("disable key");

    let codex = create_account(&db, "Team Codex", "codex-device-oauth", true).await;
    let retired = create_account(&db, "Retired Codex", "codex-device-oauth", false).await;
    create_account(&db, "Plain API", "api-key", true).await;
    let found = cycles(
        &two_cycles(),
        &[
            attempt_on("gpt-6-sol", None, &laptop, 100, 200, (1000, 0, 0)),
            attempt_on("gpt-6-sol", None, &server, 120, 180, (3000, 500, 20)),
            attempt_on("gpt-6-sol", None, &server, 1000, 1100, (100, 0, 0)),
        ],
        None,
        false,
    );
    assert_eq!(found.len(), 2);
    for (account, cycle) in [&codex, &retired]
        .into_iter()
        .flat_map(|account| found.iter().map(move |cycle| (account, cycle)))
    {
        db.store_key_quota_cycle(account, cycle, false, at(2000))
            .await
            .expect("store cycle");
    }

    let state = relay_test_state(db);
    let admin_view = get_codex_key_usage_cycles(State(state.clone()), Path(codex.clone()))
        .await
        .expect("admin cycles")
        .0;
    // The whole app, not `public_routes()` alone, so losing the line in
    // `lib.rs` fails here: the request would reach the page fallback.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address");
    let served = tokio::spawn(async move {
        axum::serve(
            listener,
            crate::app(state, std::path::PathBuf::from("missing-admin-assets")),
        )
        .await
        .expect("serve");
    });
    let endpoint = format!("http://{address}/key-usage");
    let http = aioduct::TokioClient::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .expect("build client");

    let missing = http
        .get(&endpoint)
        .expect("build request")
        .send()
        .await
        .expect("send request");
    assert_eq!(missing.status(), axum::http::StatusCode::UNAUTHORIZED);
    // A key in the URL would land in access logs, so it is not accepted.
    let in_url = http
        .get(&format!("{endpoint}?key=tokentoxication-laptop"))
        .expect("build request")
        .send()
        .await
        .expect("send request");
    assert_eq!(in_url.status(), axum::http::StatusCode::UNAUTHORIZED);
    for secret in [
        "tokentoxication-unknown",
        "tokentoxication-expired",
        "tokentoxication-disabled",
        "other-prefix-laptop",
    ] {
        let refused = http
            .get(&endpoint)
            .expect("build request")
            .bearer_auth(secret)
            .send()
            .await
            .expect("send request");
        assert_eq!(
            refused.status(),
            axum::http::StatusCode::UNAUTHORIZED,
            "{secret}"
        );
    }

    let response = http
        .get(&endpoint)
        .expect("build request")
        .bearer_auth("tokentoxication-laptop")
        .send()
        .await
        .expect("send request");
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&response.bytes().await.expect("body")).expect("JSON body");
    served.abort();

    assert_eq!(body["me"], json!({"id": laptop, "name": "Laptop"}));
    assert!(body.get("recordedAt").is_some());
    // Only active Codex subscription accounts.
    let accounts = body["accounts"].as_array().expect("accounts");
    assert_eq!(accounts.len(), 1, "{body}");
    assert_eq!(accounts[0]["id"], json!(codex));
    assert_eq!(accounts[0]["name"], "Team Codex");
    // The same cycles as the admin endpoint, other keys named too. Both go
    // through JSON text: parsing it back can move the last digit of a float.
    let admin_cycles: serde_json::Value =
        serde_json::from_str(&serde_json::to_string(&admin_view.cycles).expect("admin JSON"))
            .expect("parse admin JSON");
    assert_eq!(accounts[0]["cycles"], admin_cycles);
    let names: BTreeSet<&str> = accounts[0]["cycles"]
        .as_array()
        .expect("cycles")
        .iter()
        .flat_map(|cycle| cycle["keys"].as_array().expect("keys"))
        .filter_map(|key| key["name"].as_str())
        .collect();
    assert_eq!(names, BTreeSet::from(["Laptop", "Server"]));
}
