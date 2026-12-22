use std::{
    path::Path as FsPath,
    sync::{Arc, Mutex},
};

use axum::routing::post;
use chrono::Duration;
use serde_json::{Value, json};

use super::*;
use crate::{
    api_key_quota_usage::{
        Span, SpanPart, WEEK_SECONDS,
        recorder::{Pass, record_account},
        tests::{create_key, relay_test_state},
    },
    models::{
        CreateModelCatalogEntryRequest, CreateProviderAccountRequest,
        CreateProviderModelRouteRequest,
    },
};

const MODEL: &str = "capped-model";

/// A stored-style cycle in which each (key, rise) span had that key alone.
fn cycle_with(
    first_sample_at: DateTime<Utc>,
    reset_at: DateTime<Utc>,
    shares: &[(&str, f64)],
) -> Cycle {
    let span_start = |index: usize| first_sample_at + Duration::minutes(10 * index as i64);
    let spans = shares
        .iter()
        .enumerate()
        .map(|(index, (key, rise))| Span {
            started_at: span_start(index),
            ended_at: span_start(index + 1),
            rise: *rise,
            provisional: false,
            parts: vec![SpanPart {
                api_key_id: (*key).to_owned(),
                model: "gpt-6-sol".into(),
                tier: String::new(),
                requests: 1,
                ran: 1,
                uncached_input_tokens: 1000,
                cached_input_tokens: 0,
                output_tokens: 100,
            }],
        })
        .collect();
    Cycle {
        first_sample_at,
        ended: false,
        complete: true,
        started_at: reset_at - Duration::days(7),
        reset_at,
        observed_at: span_start(shares.len()),
        used_percent: shares.iter().map(|(_, rise)| rise).sum(),
        start_percent: 0.0,
        spans,
    }
}

fn cap(key: &str, account: &str, max_percent: f64, enabled: bool) -> KeyAccountCap {
    KeyAccountCap {
        api_key_id: key.into(),
        account_id: account.into(),
        max_percent,
        enabled,
        updated_at: Utc::now(),
    }
}

#[test]
fn a_key_is_stopped_once_its_share_of_the_current_cycle_reaches_its_cap() {
    let now = Utc::now();
    let reset_at = now + Duration::days(3);
    let cycle = cycle_with(
        now - Duration::hours(1),
        reset_at,
        &[("key-a", 30.0), ("key-b", 12.0)],
    );
    let usage = summarize(&cycle, &Weights::built_in());
    let caps = [
        cap("key-a", "account", 30.0, true),
        cap("key-b", "account", 20.0, true),
        cap("key-c", "account", 5.0, true),
        cap("key-a", "other-account", 1.0, true),
    ];

    let assessed = assess("account", &caps, Some(&usage));
    let found: Vec<(&str, f64, bool)> = assessed
        .caps
        .iter()
        .map(|cap| (cap.api_key_id.as_str(), cap.used_percent, cap.stopped))
        .collect();
    // Only the account's own caps; a key that has not used it has 0.
    assert_eq!(
        found,
        [
            ("key-a", 30.0, true),
            ("key-b", 12.0, false),
            ("key-c", 0.0, false)
        ]
    );
    assert_eq!(
        assessed.stopped(),
        HashMap::from([("key-a".to_owned(), reset_at)])
    );
    assert_eq!(
        assessed
            .cycle
            .map(|cycle| (cycle.cycle_reset_at, cycle.used_percent)),
        Some((reset_at, 42.0))
    );

    // A disabled cap is kept and shows the use, but stops nothing.
    let disabled = assess(
        "account",
        &[cap("key-a", "account", 30.0, false)],
        Some(&usage),
    );
    assert_eq!(
        (disabled.caps[0].used_percent, disabled.caps[0].stopped),
        (30.0, false)
    );
    assert!(disabled.stopped().is_empty());

    // Without a current cycle there is no use to stop on.
    let idle = assess("account", &caps, None);
    assert!(idle.cycle.is_none());
    assert!(idle.caps.iter().all(|cap| cap.used_percent == 0.0));
    assert!(idle.stopped().is_empty());
}

#[test]
fn only_an_open_cycle_before_its_reset_time_is_current() {
    let now = Utc::now();
    let open = cycle_with(
        now - Duration::hours(1),
        now + Duration::days(3),
        &[("key-a", 30.0)],
    );
    assert_eq!(
        current_cycle(Some((open.clone(), false)), now),
        Some(open.clone())
    );
    // After an early reset the recorder marks the old cycle ended, and later
    // closes it, while its reset time is still days ahead; the new one is not
    // stored until it reaches 1%.
    let ended = Cycle {
        ended: true,
        ..open.clone()
    };
    assert_eq!(current_cycle(Some((ended, false)), now), None);
    assert_eq!(current_cycle(Some((open.clone(), true)), now), None);
    // An older window upstream reports again is current while it is open.
    let newer = Cycle {
        ended: true,
        first_sample_at: open.first_sample_at + Duration::hours(2),
        ..open.clone()
    };
    assert_eq!(
        current_cycle([(newer, false), (open.clone(), false)], now),
        Some(open.clone())
    );
    let expired = Cycle {
        reset_at: now - Duration::seconds(1),
        ..open
    };
    assert_eq!(current_cycle(Some((expired, false)), now), None);
    assert_eq!(current_cycle(None, now), None);
}

/// Codex subscription accounts serving [`MODEL`], each at
/// `{base}/{name}/backend-api`. Returns their ids in the order given.
async fn seed_accounts(db: &Db, base: &str, names: &[&str]) -> Vec<String> {
    db.create_model_catalog_entry(CreateModelCatalogEntryRequest {
        id: MODEL.into(),
        display_name: String::new(),
        family: "test".into(),
        enabled: true,
        declared: Default::default(),
    })
    .await
    .expect("create model catalog entry");
    let credential = json!({
        "type": "token-toxication-codex-oauth-v1",
        "refresh": "synthetic-refresh",
        "access": "synthetic-access",
        "expires": Utc::now().timestamp_millis() + 3_600_000,
    })
    .to_string();
    let mut ids = Vec::new();
    for name in names {
        let account = db
            .create_provider_account(CreateProviderAccountRequest {
                name: (*name).into(),
                provider: "codex-subscription".into(),
                base_url: format!("{base}/{name}/backend-api"),
                auth_mode: "codex-manual-refresh".into(),
                wire_api: "openai-responses".into(),
                api_key: credential.clone(),
                is_active: true,
                max_running_requests: 0,
            })
            .await
            .expect("create provider account");
        db.create_provider_model_route(CreateProviderModelRouteRequest {
            public_model_id: MODEL.into(),
            provider_account_id: account.id.clone(),
            upstream_model_id: "upstream-model".into(),
            wire_api: "openai-responses".into(),
            role: "primary".into(),
            enabled: true,
            weight: 100,
            strip_params: Vec::new(),
        })
        .await
        .expect("create provider route");
        ids.push(account.id);
    }
    ids
}

/// The accounts route selection may offer `key`, after leaving out those in
/// `excluded` as a retry does.
async fn allowed(state: &AppState, key: &str, excluded: &[&str]) -> Result<Vec<String>, AppError> {
    let excluded: HashSet<String> = excluded.iter().map(|id| (*id).to_owned()).collect();
    let mut candidates = state
        .db
        .list_provider_route_candidates("openai-responses", MODEL)
        .await
        .expect("list candidates");
    candidates.retain(|candidate| !excluded.contains(&candidate.account.account.id));
    retain_allowed(
        &state.db,
        "openai-responses",
        MODEL,
        key,
        &mut candidates,
        &excluded,
    )
    .await?;
    let mut ids: Vec<String> = candidates
        .into_iter()
        .map(|candidate| candidate.account.account.id)
        .collect();
    ids.sort();
    Ok(ids)
}

fn sorted(ids: &[&String]) -> Vec<String> {
    let mut ids: Vec<String> = ids.iter().map(|id| (*id).clone()).collect();
    ids.sort();
    ids
}

async fn put_cap(
    state: &AppState,
    account: &str,
    key: &str,
    max_percent: f64,
    enabled: bool,
) -> Result<KeyAccountCapsResponse, AppError> {
    put_key_account_cap(
        State(state.clone()),
        Path((account.to_owned(), key.to_owned())),
        Json(PutKeyAccountCapRequest {
            max_percent,
            enabled,
        }),
    )
    .await
    .map(|Json(response)| response)
}

async fn read_caps(state: &AppState, account: &str) -> KeyAccountCapsResponse {
    get_key_account_caps(
        State(state.clone()),
        Query(KeyAccountCapsQuery {
            account: account.to_owned(),
        }),
    )
    .await
    .expect("read caps")
    .0
}

fn retry_after(refused: AppError) -> u64 {
    match refused {
        AppError::TooManyRequestsWithRetryAfter(message, seconds) => {
            assert!(message.contains("share"), "{message}");
            seconds
        }
        other => panic!("expected this feature's 429, got {other:?}"),
    }
}

#[tokio::test]
async fn a_stored_share_stops_the_key_until_the_cap_is_raised_or_disabled_or_the_cycle_ends() {
    let db = Db::open(FsPath::new(":memory:")).await.expect("open db");
    db.ensure_key_quota_tables().await.expect("create tables");
    let accounts = seed_accounts(&db, "http://127.0.0.1:9", &["a", "b"]).await;
    let (a, b) = (&accounts[0], &accounts[1]);
    let laptop = create_key(&db, "Laptop", "tokentoxication-laptop", None).await;
    let server = create_key(&db, "Server", "tokentoxication-server", None).await;
    let now = Utc::now();
    let reset_at = now + Duration::days(3);
    let cycle = cycle_with(
        now - Duration::hours(2),
        reset_at,
        &[(&laptop, 30.0), (&server, 10.0)],
    );
    db.store_key_quota_cycle(a, &cycle, false, now)
        .await
        .expect("store cycle");
    let state = relay_test_state(db);
    let both = sorted(&[a, b]);

    refresh(&state).await.expect("refresh");
    assert_eq!(allowed(&state, &laptop, &[]).await.expect("allowed"), both);

    // Setting the cap applies it at once.
    let set = put_cap(&state, a, &laptop, 30.0, true)
        .await
        .expect("set cap");
    assert_eq!(set.account.caps.len(), 1);
    let status = &set.account.caps[0];
    assert_eq!(status.name.as_deref(), Some("Laptop"));
    assert_eq!((status.used_percent, status.stopped), (30.0, true));
    assert_eq!(
        set.account.cycle.as_ref().map(|cycle| cycle.cycle_reset_at),
        Some(reset_at)
    );
    assert_eq!(set.keys.len(), 2);
    assert_eq!(
        allowed(&state, &laptop, &[]).await.expect("allowed"),
        [b.as_str()]
    );
    // Other keys, and the key elsewhere, are not affected.
    assert_eq!(allowed(&state, &server, &[]).await.expect("allowed"), both);
    // The stop list is rebuilt from the tables alone, as at start-up.
    refresh(&state).await.expect("refresh");
    assert_eq!(
        allowed(&state, &laptop, &[]).await.expect("allowed"),
        [b.as_str()]
    );

    let raised = put_cap(&state, a, &laptop, 50.0, true)
        .await
        .expect("raise cap");
    assert!(!raised.account.caps[0].stopped);
    assert_eq!(allowed(&state, &laptop, &[]).await.expect("allowed"), both);

    // Switched off, the cap is kept but not applied.
    let disabled = put_cap(&state, a, &laptop, 30.0, false)
        .await
        .expect("disable cap");
    let status = &disabled.account.caps[0];
    assert_eq!(
        (status.max_percent, status.enabled, status.stopped),
        (30.0, false, false)
    );
    assert_eq!(allowed(&state, &laptop, &[]).await.expect("allowed"), both);
    put_cap(&state, a, &laptop, 30.0, true)
        .await
        .expect("enable cap");
    assert_eq!(
        allowed(&state, &laptop, &[]).await.expect("allowed"),
        [b.as_str()]
    );

    // An early reset: the old cycle has ended while its reset time is ahead.
    let ended = Cycle {
        ended: true,
        ..cycle.clone()
    };
    state
        .db
        .store_key_quota_cycle(a, &ended, false, now)
        .await
        .expect("end cycle");
    refresh(&state).await.expect("refresh");
    assert_eq!(allowed(&state, &laptop, &[]).await.expect("allowed"), both);

    // The next cycle counts from zero.
    let next = cycle_with(
        now - Duration::minutes(30),
        now + Duration::days(7),
        &[(&laptop, 5.0)],
    );
    state
        .db
        .store_key_quota_cycle(a, &next, false, now)
        .await
        .expect("store next cycle");
    refresh(&state).await.expect("refresh");
    assert_eq!(allowed(&state, &laptop, &[]).await.expect("allowed"), both);

    // Removing the cap stops nothing, and a missing cap is reported.
    let over = cycle_with(
        now - Duration::minutes(20),
        now + Duration::days(7),
        &[(&laptop, 40.0)],
    );
    state
        .db
        .store_key_quota_cycle(a, &over, false, now)
        .await
        .expect("store used cycle");
    refresh(&state).await.expect("refresh");
    assert_eq!(
        allowed(&state, &laptop, &[]).await.expect("allowed"),
        [b.as_str()]
    );
    let removed = delete_key_account_cap(State(state.clone()), Path((a.clone(), laptop.clone())))
        .await
        .expect("delete cap")
        .0;
    assert!(removed.account.caps.is_empty());
    assert_eq!(allowed(&state, &laptop, &[]).await.expect("allowed"), both);
    let missing = delete_key_account_cap(State(state.clone()), Path((a.clone(), laptop.clone())))
        .await
        .expect_err("nothing to delete");
    assert!(matches!(missing, AppError::NotFound(_)));
}

#[tokio::test]
async fn a_cycle_past_its_reset_time_stops_nothing_before_the_recorder_sees_the_next() {
    let db = Db::open(FsPath::new(":memory:")).await.expect("open db");
    db.ensure_key_quota_tables().await.expect("create tables");
    let accounts = seed_accounts(&db, "http://127.0.0.1:9", &["a"]).await;
    let laptop = create_key(&db, "Laptop", "tokentoxication-laptop", None).await;
    let now = Utc::now();
    let expired = cycle_with(
        now - Duration::days(7),
        now - Duration::minutes(1),
        &[(&laptop, 90.0)],
    );
    db.store_key_quota_cycle(&accounts[0], &expired, false, now)
        .await
        .expect("store cycle");
    let state = relay_test_state(db);
    let set = put_cap(&state, &accounts[0], &laptop, 10.0, true)
        .await
        .expect("set cap");
    assert!(set.account.cycle.is_none());
    assert_eq!(
        (
            set.account.caps[0].used_percent,
            set.account.caps[0].stopped
        ),
        (0.0, false)
    );
    assert_eq!(
        allowed(&state, &laptop, &[]).await.expect("allowed"),
        accounts
    );
}

#[tokio::test]
async fn a_key_stopped_everywhere_waits_for_the_first_reset_unless_another_account_may_serve_it_soon()
 {
    let db = Db::open(FsPath::new(":memory:")).await.expect("open db");
    db.ensure_key_quota_tables().await.expect("create tables");
    let accounts = seed_accounts(&db, "http://127.0.0.1:9", &["a", "b"]).await;
    let (a, b) = (&accounts[0], &accounts[1]);
    let laptop = create_key(&db, "Laptop", "tokentoxication-laptop", None).await;
    let now = Utc::now();
    for (account, days) in [(a, 2), (b, 3)] {
        let cycle = cycle_with(
            now - Duration::hours(1),
            now + Duration::days(days),
            &[(&laptop, 30.0)],
        );
        db.store_key_quota_cycle(account, &cycle, false, now)
            .await
            .expect("store cycle");
    }
    let state = relay_test_state(db);
    let two_days = Duration::days(2).num_seconds().unsigned_abs();

    put_cap(&state, a, &laptop, 30.0, true)
        .await
        .expect("cap on a");
    assert_eq!(
        allowed(&state, &laptop, &[]).await.expect("allowed"),
        [b.as_str()]
    );
    // b failed earlier in this request but is not capped: a new request may
    // get through there, so the wait asked for is a minute, not two days.
    let refused = allowed(&state, &laptop, &[b]).await.expect_err("refused");
    assert_eq!(retry_after(refused), 60);

    put_cap(&state, b, &laptop, 30.0, true)
        .await
        .expect("cap on b");
    for excluded in [&[][..], &[b.as_str()][..]] {
        let refused = allowed(&state, &laptop, excluded)
            .await
            .expect_err("refused");
        let seconds = retry_after(refused);
        assert!((two_days - 120..=two_days).contains(&seconds), "{seconds}");
    }

    // b is rate limited for now, so it is not a candidate; a is capped. The
    // candidates are left empty for upstream's own "rate limited" answer,
    // which asks to retry in a minute, rather than a wait of two days.
    let _caps = delete_key_account_cap(State(state.clone()), Path((b.clone(), laptop.clone())))
        .await
        .expect("remove cap on b");
    state
        .db
        .record_provider_limit(
            b,
            None,
            "rate_limited",
            "upstream_rate_limited",
            Some(now + Duration::minutes(10)),
        )
        .await
        .expect("limit b");
    assert_eq!(
        allowed(&state, &laptop, &[])
            .await
            .expect("left to upstream"),
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn caps_are_validated_and_only_set_on_codex_subscription_accounts() {
    let db = Db::open(FsPath::new(":memory:")).await.expect("open db");
    db.ensure_key_quota_tables().await.expect("create tables");
    let accounts = seed_accounts(&db, "http://127.0.0.1:9", &["a"]).await;
    let laptop = create_key(&db, "Laptop", "tokentoxication-laptop", None).await;
    let plain = db
        .create_provider_account(CreateProviderAccountRequest {
            name: "Plain API".into(),
            provider: "openai".into(),
            base_url: "https://example.test".into(),
            auth_mode: "api-key".into(),
            wire_api: String::new(),
            api_key: "upstream-secret".into(),
            is_active: true,
            max_running_requests: 0,
        })
        .await
        .expect("create plain account")
        .id;
    let state = relay_test_state(db);

    for max_percent in [0.0, -5.0, 100.5, f64::NAN] {
        let refused = put_cap(&state, &accounts[0], &laptop, max_percent, true)
            .await
            .expect_err("out of range");
        assert!(matches!(refused, AppError::BadRequest(_)), "{max_percent}");
    }
    let refused = put_cap(&state, &plain, &laptop, 30.0, true)
        .await
        .expect_err("not a Codex subscription account");
    assert!(matches!(refused, AppError::BadRequest(_)));
    let refused = put_cap(&state, &accounts[0], "no-such-key", 30.0, true)
        .await
        .expect_err("unknown key");
    assert!(matches!(refused, AppError::NotFound(_)));
    let refused = put_cap(&state, "no-such-account", &laptop, 30.0, true)
        .await
        .expect_err("unknown account");
    assert!(matches!(refused, AppError::NotFound(_)));

    let set = put_cap(&state, &accounts[0], &laptop, 100.0, true)
        .await
        .expect("a whole account is allowed");
    assert_eq!(set.account.caps[0].max_percent, 100.0);
    let read = get_key_account_caps(
        State(state.clone()),
        Query(KeyAccountCapsQuery {
            account: accounts[0].clone(),
        }),
    )
    .await
    .expect("read caps")
    .0;
    assert_eq!(read, set);
    // `enabled` may be left out and then applies.
    let body: PutKeyAccountCapRequest =
        serde_json::from_value(json!({"maxPercent": 25})).expect("parse request");
    assert!(body.enabled);
}

#[tokio::test]
async fn through_the_app_a_capped_key_moves_to_another_account_then_gets_this_features_429() {
    let hits = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let answer = |name: &'static str, hits: Arc<Mutex<Vec<&'static str>>>| {
        post(move || {
            let hits = hits.clone();
            async move {
                hits.lock().expect("hits").push(name);
                Json(json!({"id": "synthetic", "usage": {"input_tokens": 1}}))
            }
        })
    };
    let upstream = Router::new()
        .route("/a/backend-api/codex/responses", answer("a", hits.clone()))
        .route("/b/backend-api/codex/responses", answer("b", hits.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind upstream");
    let base = format!(
        "http://{}",
        listener.local_addr().expect("upstream address")
    );
    let upstream = tokio::spawn(async move {
        axum::serve(listener, upstream)
            .await
            .expect("serve upstream");
    });

    let db = Db::open(FsPath::new(":memory:")).await.expect("open db");
    db.ensure_key_quota_tables().await.expect("create tables");
    let accounts = seed_accounts(&db, &base, &["a", "b"]).await;
    let (a, b) = (&accounts[0], &accounts[1]);
    let laptop = create_key(&db, "Laptop", "tokentoxication-laptop", None).await;
    create_key(&db, "Server", "tokentoxication-server", None).await;
    let now = Utc::now();
    for (account, days) in [(a, 2), (b, 3)] {
        let cycle = cycle_with(
            now - Duration::hours(1),
            now + Duration::days(days),
            &[(&laptop, 30.0)],
        );
        db.store_key_quota_cycle(account, &cycle, false, now)
            .await
            .expect("store cycle");
    }
    let state = relay_test_state(db);
    put_cap(&state, a, &laptop, 30.0, true)
        .await
        .expect("cap on a");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind relay");
    let address = listener.local_addr().expect("relay address");
    let app = crate::app(
        state.clone(),
        std::path::PathBuf::from("missing-admin-assets"),
    );
    let served = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve relay");
    });
    let http = aioduct::TokioClient::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .expect("build client");
    let relay = |secret: &'static str| {
        let http = http.clone();
        async move {
            let response = http
                .post(&format!("http://{address}/openai/v1/responses"))
                .expect("build request")
                .bearer_auth(secret)
                .header_str("content-type", "application/json")
                .expect("content type")
                .body(json!({"model": MODEL, "input": "synthetic", "stream": false}).to_string())
                .send()
                .await
                .expect("send request");
            let status = response.status();
            let retry_after = response
                .headers()
                .get("retry-after")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok());
            let body: Value = serde_json::from_slice(&response.bytes().await.expect("body"))
                .unwrap_or(Value::Null);
            (status, retry_after, body)
        }
    };

    // The caps endpoints sit behind the admin login like the rest.
    let anonymous = http
        .get(&format!(
            "http://{address}/admin/api/key-account-caps?account={a}"
        ))
        .expect("build request")
        .send()
        .await
        .expect("send request");
    assert_eq!(anonymous.status(), axum::http::StatusCode::UNAUTHORIZED);

    // With its share of a used, the key only ever gets b.
    for _ in 0..6 {
        let (status, _, body) = relay("tokentoxication-laptop").await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    }
    assert_eq!(*hits.lock().expect("hits"), ["b"; 6]);

    // With both used up, the key is told why and until when.
    put_cap(&state, b, &laptop, 30.0, true)
        .await
        .expect("cap on b");
    let (status, retry_after, body) = relay("tokentoxication-laptop").await;
    assert_eq!(status, axum::http::StatusCode::TOO_MANY_REQUESTS, "{body}");
    let two_days = Duration::days(2).num_seconds().unsigned_abs();
    let retry_after = retry_after.expect("Retry-After");
    assert!(
        (two_days - 120..=two_days).contains(&retry_after),
        "{retry_after}"
    );
    let message = body["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("share of this Codex account"), "{body}");
    assert_eq!(hits.lock().expect("hits").len(), 6);

    // Another key is not affected.
    let (status, _, body) = relay("tokentoxication-server").await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    served.abort();
    upstream.abort();
}

/// Stops a key on account "a" through the real write paths (upstream's quota
/// sampling, the request log and the recorder), then records one more sample,
/// two minutes ago, at the percentage and reset time `reset` gives from that
/// time and the old reset time. Tells which accounts the key may use before
/// and after, as names, and how the cycle that stopped it was stored.
async fn stop_then_sample(
    reset: impl FnOnce(DateTime<Utc>, DateTime<Utc>) -> (f64, DateTime<Utc>),
) -> Stopped {
    let db = Db::open(FsPath::new(":memory:")).await.expect("open db");
    db.ensure_key_quota_tables().await.expect("create tables");
    let accounts = seed_accounts(&db, "http://127.0.0.1:9", &["a", "b"]).await;
    let a = &accounts[0];
    let laptop = create_key(&db, "Laptop", "tokentoxication-laptop", None).await;
    let now = Utc::now();
    let minutes_ago = |minutes: i64| now - Duration::minutes(minutes);
    let sample = |taken: DateTime<Utc>, used: f64, reset_at: DateTime<Utc>| {
        let (db, account) = (db.clone(), a.clone());
        async move {
            let quota = serde_json::from_value(json!({
                "accountId": account, "authMode": "codex-manual-refresh",
                "endpoint": "https://example.test/usage", "planType": "plus",
                "limits": [{"limitId": "codex", "displayName": "Codex",
                    "secondaryWindow": {"usedPercent": used, "limitWindowSeconds": WEEK_SECONDS,
                                        "resetAt": reset_at}}]
            }))
            .expect("quota fixture");
            db.record_capacity_sample(
                &quota,
                taken,
                taken + Duration::seconds(1),
                true,
                minutes_ago(60),
            )
            .await
            .expect("record sample");
        }
    };
    let old_reset = now + Duration::days(3);
    sample(minutes_ago(10), 10.0, old_reset).await;
    let request = serde_json::from_value(json!({
        "id": "1", "apiKeyId": laptop, "providerAccountId": a, "method": "POST",
        "path": "/responses", "statusCode": 200, "latencyMs": 60_000, "inputTokens": 1000,
        "cachedInputTokens": 0, "outputTokens": 10, "costUsd": 0.0, "createdAt": minutes_ago(8),
        "upstreamModel": "gpt-6-sol"
    }))
    .expect("request log fixture");
    db.insert_request_log(request).await.expect("insert log");
    sample(minutes_ago(6), 40.0, old_reset).await;
    let pass = Pass {
        now,
        running_since: None,
        settle: Duration::seconds(900),
        history_days: 80,
    };
    record_account(&db, a, pass).await.expect("record cycle");
    let state = relay_test_state(db.clone());

    // The key's request explains the rise from 10% to 40%.
    let set = put_cap(&state, a, &laptop, 30.0, true)
        .await
        .expect("set cap");
    assert_eq!(
        (
            set.account.caps[0].used_percent,
            set.account.caps[0].stopped
        ),
        (30.0, true)
    );
    let names = |ids: Vec<String>| -> Vec<&'static str> {
        let mut names: Vec<&'static str> = ids
            .iter()
            .map(|id| if id == &accounts[0] { "a" } else { "b" })
            .collect();
        names.sort_unstable();
        names
    };
    let before = names(allowed(&state, &laptop, &[]).await.expect("allowed"));

    let (used, reset_at) = reset(minutes_ago(2), old_reset);
    sample(minutes_ago(2), used, reset_at).await;
    record_account(&state.db, a, pass)
        .await
        .expect("record reset");
    let stored = state
        .db
        .analytics
        .read({
            let a = a.clone();
            move |conn| Db::read_key_quota_cycles(conn, &a, 10)
        })
        .await
        .expect("read cycles");
    let stopping = stored
        .iter()
        .filter(|(cycle, _)| cycle.used_percent == 40.0)
        .map(|(cycle, closed)| (cycle.ended, *closed))
        .collect();
    refresh(&state).await.expect("refresh");
    let after = names(allowed(&state, &laptop, &[]).await.expect("allowed"));
    Stopped {
        before,
        after,
        stopping,
        state,
        laptop,
        account: a.clone(),
        now,
    }
}

struct Stopped {
    before: Vec<&'static str>,
    after: Vec<&'static str>,
    stopping: Vec<(bool, bool)>,
    state: AppState,
    laptop: String,
    account: String,
    now: DateTime<Utc>,
}

#[tokio::test]
async fn an_early_reset_frees_a_stopped_key_as_soon_as_the_recorder_sees_it() {
    // Days before the old reset time, the quota starts over. The new window
    // is not stored at 0%, and the old cycle is too recent to close, but the
    // first sample of the new window ends it.
    let stopped = stop_then_sample(|taken, _| (0.0, taken + Duration::days(7))).await;
    assert_eq!(stopped.before, ["b"]);
    assert_eq!(stopped.stopping, [(true, false)]);
    assert_eq!(stopped.after, ["a", "b"]);
}

#[tokio::test]
async fn quota_that_grows_without_moving_the_reset_time_frees_a_stopped_key_too() {
    // Some quota comes back (40% used drops to 15%) while the reset time
    // stays: the key starts over from there.
    let old_reset = std::cell::Cell::new(None);
    let stopped = stop_then_sample(|_, reset_at| {
        old_reset.set(Some(reset_at));
        (15.0, reset_at)
    })
    .await;
    assert_eq!(stopped.before, ["b"]);
    assert_eq!(stopped.stopping, [(true, false)]);
    assert_eq!(stopped.after, ["a", "b"]);

    // Its next request takes the account from 15% to 20%: the key has used 5,
    // not 20, and the 15 left from before is shown as such.
    let Stopped {
        state,
        laptop,
        account,
        now,
        ..
    } = stopped;
    let request = serde_json::from_value(json!({
        "id": "2", "apiKeyId": laptop, "providerAccountId": account, "method": "POST",
        "path": "/responses", "statusCode": 200, "latencyMs": 30_000, "inputTokens": 1000,
        "cachedInputTokens": 0, "outputTokens": 10, "costUsd": 0.0,
        "createdAt": now - Duration::seconds(90), "upstreamModel": "gpt-6-sol"
    }))
    .expect("request log fixture");
    state
        .db
        .insert_request_log(request)
        .await
        .expect("insert log");
    let quota = serde_json::from_value(json!({
        "accountId": account, "authMode": "codex-manual-refresh",
        "endpoint": "https://example.test/usage", "planType": "plus",
        "limits": [{"limitId": "codex", "displayName": "Codex",
            "secondaryWindow": {"usedPercent": 20.0, "limitWindowSeconds": WEEK_SECONDS,
                                "resetAt": old_reset.get().expect("old reset")}}]
    }))
    .expect("quota fixture");
    let taken = now - Duration::seconds(30);
    state
        .db
        .record_capacity_sample(
            &quota,
            taken,
            taken + Duration::seconds(1),
            true,
            now - Duration::minutes(60),
        )
        .await
        .expect("record sample");
    let pass = Pass {
        now,
        running_since: None,
        settle: Duration::seconds(900),
        history_days: 80,
    };
    record_account(&state.db, &account, pass)
        .await
        .expect("record use");
    let caps = read_caps(&state, &account).await;
    let cycle = caps.account.cycle.expect("current cycle");
    assert_eq!((cycle.used_percent, cycle.start_percent), (20.0, 15.0));
    assert_eq!(
        (
            caps.account.caps[0].used_percent,
            caps.account.caps[0].stopped
        ),
        (5.0, false)
    );
}

#[tokio::test]
async fn a_table_from_step_two_gets_the_columns_added_since() {
    let path = std::env::temp_dir().join(format!(
        "token-toxication-caps-{}.sqlite3",
        uuid::Uuid::new_v4()
    ));
    {
        let old = rusqlite::Connection::open(&path).expect("open old database");
        old.execute_batch(
            "CREATE TABLE api_key_quota_cycles (
                 account_id TEXT NOT NULL, cycle_id INTEGER NOT NULL, started_at TEXT NOT NULL,
                 reset_at TEXT NOT NULL, observed_at TEXT NOT NULL, used_percent REAL NOT NULL,
                 closed INTEGER NOT NULL, updated_at TEXT NOT NULL,
                 PRIMARY KEY(account_id, cycle_id));
             INSERT INTO api_key_quota_cycles VALUES
                 ('account', 1, '2026-12-01T00:00:00Z', '2026-12-08T00:00:00Z',
                  '2026-12-02T00:00:00Z', 50, 1, '2026-12-02T00:00:00Z'),
                 ('account', 2, '2026-12-08T00:00:00Z', '2099-12-15T00:00:00Z',
                  '2026-12-09T00:00:00Z', 5, 0, '2026-12-09T00:00:00Z');",
        )
        .expect("create the table as step 2 left it");
    }
    let db = Db::open(&path).await.expect("open db");
    db.ensure_key_quota_tables().await.expect("add column");
    db.ensure_key_quota_tables().await.expect("already there");
    let read = db
        .analytics
        .read(|conn| Db::read_key_quota_cycles(conn, "account", 10))
        .await
        .expect("read cycles");
    // A row closed before the column existed still reads as ended.
    let found: Vec<(bool, bool, f64)> = read
        .iter()
        .map(|(cycle, closed)| (cycle.ended, *closed, cycle.start_percent))
        .collect();
    assert_eq!(found, [(false, false, 0.0), (true, true, 0.0)]);
    drop(db);
    for file in [
        path.clone(),
        path.with_extension("sqlite3-wal"),
        path.with_extension("sqlite3-shm"),
    ] {
        let _ = std::fs::remove_file(file);
    }
}

#[tokio::test]
async fn a_cycle_cut_out_of_a_closed_one_is_not_stored_beside_it() {
    let db = Db::open(FsPath::new(":memory:")).await.expect("open db");
    db.ensure_key_quota_tables().await.expect("create tables");
    let now = Utc::now();
    let closed = cycle_with(
        now - Duration::days(6),
        now - Duration::days(1),
        &[("key-a", 30.0)],
    );
    assert!(
        db.store_key_quota_cycle("account", &closed, true, now)
            .await
            .expect("store closed cycle")
    );
    // The tail of the closed cycle, as a later rule might cut it off.
    let tail = Cycle {
        first_sample_at: closed.first_sample_at + Duration::hours(1),
        start_percent: 10.0,
        ..closed.clone()
    };
    assert!(
        !db.store_key_quota_cycle("account", &tail, false, now)
            .await
            .expect("store tail")
    );
    // A cycle that goes on past the closed one is the next cycle.
    let next = Cycle {
        first_sample_at: closed.observed_at + Duration::minutes(3),
        observed_at: closed.observed_at + Duration::hours(2),
        ..closed.clone()
    };
    assert!(
        db.store_key_quota_cycle("account", &next, false, now)
            .await
            .expect("store next")
    );
    let stored = db
        .analytics
        .read(|conn| Db::read_key_quota_cycles(conn, "account", 10))
        .await
        .expect("read cycles");
    // Cycles are known by their first sample's millisecond.
    let ids: Vec<i64> = stored
        .iter()
        .map(|(cycle, _)| cycle.first_sample_at.timestamp_millis())
        .collect();
    assert_eq!(
        ids,
        [next.first_sample_at, closed.first_sample_at].map(|at| at.timestamp_millis())
    );
}
