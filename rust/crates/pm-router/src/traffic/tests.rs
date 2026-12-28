use super::*;
use std::time::Duration;

#[test]
fn metrics_group_samples_under_one_counter_type_per_family() {
    let traffic = Arc::new(Traffic::new(TrafficConfig::default()));
    let auth = AuthContext {
        member_id: Some("a\"b\\c\nd".into()),
        ..Default::default()
    };
    for query in [Query::TASKS, Query::QUEUE] {
        traffic.apply(&Method::GET, &auth, query, Response::new(Body::from("abc")));
    }
    let mut output = String::new();
    traffic.append_metrics(&mut output);
    let mut lines = output.lines().filter(|line| !line.starts_with("# HELP "));
    for (metric, value) in [
        ("requests", 1),
        ("body_bytes", 3),
        ("over_limit", 0),
        ("rejected", 0),
    ] {
        let name = format!("proofmesh_query_{metric}_total");
        assert_eq!(lines.next().unwrap(), format!("# TYPE {name} counter"));
        for route in ["dispatch_queue", "tasks"] {
            assert_eq!(
                lines.next().unwrap(),
                format!(r#"{name}{{kind="member",member="a\"b\\c\nd",route="{route}"}} {value}"#)
            );
        }
    }
    assert_eq!(lines.next(), None);
}

#[test]
fn empty_responses_spend_request_units_even_while_repaying_byte_debt() {
    let config = TrafficConfig {
        mode: TrafficMode::Enforce,
        member_bytes_per_sec: 10,
        global_bytes_per_sec: 10,
        requests_per_sec: 4,
        burst_seconds: 1,
        daily_bytes: 10,
    };
    let traffic = Traffic::new(config);
    let mut ledger = traffic.ledger.lock().unwrap();
    let now = Instant::now();
    let (id, _, admitted) = ledger.charge(Principal::PublicOverflow, Query::TASKS, None, now, 1);
    assert!(admitted);
    ledger.record_frame(&id, Query::TASKS, 20, admitted, now, 1);
    let mut allowed = |bytes| {
        let (_, _, admitted) = ledger.charge(id.clone(), Query::TASKS, Some(bytes), now, 1);
        admitted
    };
    assert!(!allowed(1));
    assert!(allowed(0));
    assert!(!allowed(0));
    assert_eq!(ledger.used, 20);
}

#[test]
fn failed_global_check_does_not_spend_member_credit_and_daily_resets() {
    let config = TrafficConfig {
        mode: TrafficMode::Enforce,
        member_bytes_per_sec: 10,
        global_bytes_per_sec: 12,
        requests_per_sec: 8,
        burst_seconds: 1,
        daily_bytes: 22,
    };
    let traffic = Traffic::new(config);
    let mut ledger = traffic.ledger.lock().unwrap();
    let start = Instant::now();
    let mut send = |id, bytes, seconds| {
        let (_, wait, _) = ledger.charge(
            id,
            Query::TASK,
            Some(bytes),
            start + Duration::from_secs(seconds),
            86390 + seconds,
        );
        wait
    };
    assert_eq!(send(Principal::PublicOverflow, 10, 0), 0);
    assert_eq!(send(Principal::Host, 10, 0), 1);
    assert_eq!(send(Principal::Host, 2, 0), 0);
    assert_eq!(send(Principal::PublicOverflow, 10, 1), 0);
    assert_eq!(send(Principal::Host, 1, 2), 8);
    assert_eq!(send(Principal::Host, 1, 10), 0);
}

#[test]
fn delayed_frame_spends_credit_on_arrival_after_midnight() {
    let config = TrafficConfig {
        mode: TrafficMode::Enforce,
        member_bytes_per_sec: 10,
        global_bytes_per_sec: 10,
        requests_per_sec: 100,
        burst_seconds: 1,
        daily_bytes: 10,
    };
    let traffic = Traffic::new(config);
    let mut ledger = traffic.ledger.lock().unwrap();
    let start = Instant::now();
    let (id, _, admitted) =
        ledger.charge(Principal::PublicOverflow, Query::TASK, None, start, 86399);
    assert!(admitted);
    let midnight = start + Duration::from_secs(1);
    ledger.record_frame(&id, Query::TASK, 10, admitted, midnight, 86400);
    assert_eq!(ledger.day, 1);
    assert_eq!(ledger.used, 10);
    let (_, wait, allowed) = ledger.charge(id.clone(), Query::TASK, Some(1), midnight, 86400);
    assert!(!allowed);
    assert_eq!(wait, 86400);
    assert_eq!(ledger.members[&id].bytes.tokens, 0.0);
    assert_eq!(ledger.global.tokens, 0.0);
}

#[test]
fn large_response_debt_is_repaid_and_refill_is_capped() {
    let mut bucket = Bucket::new(Instant::now(), 10, 2);
    let start = Instant::now();
    assert_eq!(bucket.wait(start, 50), 0.0);
    bucket.tokens -= 50.0;
    assert_eq!(bucket.wait(start + Duration::from_secs(1), 10), 3.0);
    assert_eq!(bucket.wait(start + Duration::from_secs(100), 50), 0.0);
    assert_eq!(bucket.tokens, 20.0);
}

#[tokio::test]
async fn streamed_fallback_counts_frames_and_preserves_the_body() {
    let traffic = Arc::new(Traffic::new(TrafficConfig {
        mode: TrafficMode::Enforce,
        daily_bytes: 7,
        ..Default::default()
    }));
    let query = Query::mcp("tools/call", Some("inspect_task"), Some("summary")).unwrap();
    assert_eq!(
        Query::mcp("tools/call", Some("inspect_task"), Some("overview"))
            .unwrap()
            .name,
        "mcp_get_task_overview"
    );
    assert_eq!(
        Query::mcp("tools/call", Some("list_work"), Some("dispatch_queue"))
            .unwrap()
            .name,
        "mcp_get_dispatch_queue"
    );
    assert!(Query::mcp("tools/call", Some("list_work"), Some("open_nodes")).is_none());
    assert!(Query::mcp("tools/call", Some("list_tasks"), None).is_none());
    let stream = || Response::new(Body::from_stream(Body::from("payload").into_data_stream()));
    let response = traffic.apply(&Method::POST, &AuthContext::default(), query, stream());
    assert_eq!(
        response.into_body().collect().await.unwrap().to_bytes(),
        "payload"
    );
    let next = traffic.apply(&Method::POST, &AuthContext::default(), query, stream());
    assert_eq!(next.status(), StatusCode::TOO_MANY_REQUESTS);
    let mut unchanged = Response::new(Body::from_stream(Body::empty().into_data_stream()));
    *unchanged.status_mut() = StatusCode::NOT_MODIFIED;
    let response = traffic.apply(
        &Method::GET,
        &AuthContext::default(),
        Query::TASKS,
        unchanged,
    );
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    let mut metrics = String::new();
    traffic.append_metrics(&mut metrics);
    assert!(metrics
        .lines()
        .any(|line| line.starts_with("proofmesh_query_body_bytes_total") && line.ends_with(" 7")));
}

#[test]
fn concurrent_reads_cannot_overspend_a_shared_budget() {
    let traffic = Arc::new(Traffic::new(TrafficConfig {
        mode: TrafficMode::Enforce,
        daily_bytes: 8,
        ..Default::default()
    }));
    let workers: Vec<_> = (0..16)
        .map(|_| {
            let traffic = Arc::clone(&traffic);
            std::thread::spawn(move || {
                let response = traffic.apply(
                    &Method::GET,
                    &AuthContext::default(),
                    Query::TASKS,
                    Response::new(Body::from("ab")),
                );
                response.status()
            })
        })
        .collect();
    let passed = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .filter(|status| *status == StatusCode::OK)
        .count();
    assert_eq!(passed, 4);
}

fn public_ip(index: usize) -> Principal {
    Principal::PublicIp(std::net::Ipv4Addr::from(0xc000_0200 + index as u32).into())
}

#[test]
fn oversized_live_drains_one_burst_but_accounts_for_all_bytes() {
    let config = TrafficConfig {
        mode: TrafficMode::Enforce,
        member_bytes_per_sec: 524_288,
        requests_per_sec: 24,
        burst_seconds: 15,
        ..Default::default()
    };
    let traffic = Arc::new(Traffic::new(config));
    const SIZE: u64 = 11 * 1024 * 1024;
    let response = traffic.apply(
        &Method::GET,
        public_ip(1),
        Query::LIVE,
        Response::new(Body::from(vec![0; SIZE as usize])),
    );
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.body().size_hint().exact(), Some(SIZE));
    let mut metrics = String::new();
    traffic.append_metrics(&mut metrics);
    assert!(metrics.contains(&format!(
        r#"proofmesh_query_body_bytes_total{{kind="public",member="",route="cluster_live"}} {SIZE}"#
    )));

    let mut ledger = traffic.ledger.lock().unwrap();
    let first = &ledger.members[&public_ip(1)];
    let now = first.bytes.updated;
    assert_eq!(first.bytes.tokens, 0.0);
    assert_eq!(first.requests.tokens, 24.0 * 15.0 - 4.0);
    assert_eq!(ledger.used, SIZE);
    assert_eq!(ledger.global.tokens, ledger.global.capacity - SIZE as f64);
    assert_eq!(ledger.preflight(public_ip(1), Query::LIVE, now, 1), 0);
    assert!(ledger.charge(public_ip(1), Query::LIVE, Some(0), now, 1).2);
    assert_eq!(
        ledger
            .charge(public_ip(1), Query::LIVE, Some(SIZE), now, 1)
            .1,
        15
    );
    assert!(
        ledger
            .charge(public_ip(2), Query::LIVE, Some(SIZE), now, 1)
            .2
    );
    assert_eq!(ledger.used, 2 * SIZE);
    let later = now + Duration::from_secs(1);
    assert!(
        ledger
            .charge(public_ip(1), Query::TASK, Some(524_288), later, 2)
            .2
    );
}

#[test]
fn ip_flood_is_bounded_and_public_counters_survive_eviction() {
    let traffic = Traffic::new(TrafficConfig {
        mode: TrafficMode::Enforce,
        requests_per_sec: 4,
        burst_seconds: 1,
        ..Default::default()
    });
    let mut ledger = traffic.ledger.lock().unwrap();
    let now = Instant::now();
    for index in 0..2 * MAX_PUBLIC_IPS {
        let (id, _, admitted) = ledger.charge(public_ip(index), Query::LIVE, Some(1), now, 1);
        if index < MAX_PUBLIC_IPS {
            assert_eq!(id, public_ip(index));
            assert!(admitted);
        } else {
            assert_eq!(id, Principal::PublicOverflow);
            assert_eq!(admitted, index == MAX_PUBLIC_IPS);
        }
    }
    assert_eq!(ledger.public_count, MAX_PUBLIC_IPS);
    assert_eq!(ledger.members.len(), MAX_PUBLIC_IPS + 1);
    assert_eq!(ledger.preflight(public_ip(0), Query::LIVE, now, 1), 1);
    assert_eq!(
        ledger.preflight(public_ip(2 * MAX_PUBLIC_IPS), Query::LIVE, now, 1),
        1
    );
    assert!(
        ledger
            .charge(Principal::Loopback, Query::LIVE, Some(1), now, 1)
            .2
    );
    let named = Principal::Member("Ada".into());
    assert_eq!(
        ledger.charge(named.clone(), Query::LIVE, Some(1), now, 1).0,
        named
    );

    // Keep one active IP. Only fully replenished idle entries can be recycled.
    let later = now + PUBLIC_IDLE;
    assert!(
        ledger
            .charge(public_ip(0), Query::LIVE, Some(1), later, 61)
            .2
    );
    let fresh = public_ip(2 * MAX_PUBLIC_IPS);
    assert_eq!(
        ledger
            .charge(fresh.clone(), Query::LIVE, Some(1), later, 61)
            .0,
        fresh
    );
    assert_eq!(ledger.public_count, 2);
    assert!(ledger.members.contains_key(&public_ip(0)));
    assert!(!ledger.members.contains_key(&public_ip(1)));
    assert_eq!(ledger.totals.len(), 2);
    drop(ledger);

    let mut metrics = String::new();
    traffic.append_metrics(&mut metrics);
    let rows: Vec<_> = metrics
        .lines()
        .filter(|line| line.contains("kind=\"public\""))
        .collect();
    assert_eq!(rows.len(), 4);
    for (metric, count) in [
        ("requests", 2 * MAX_PUBLIC_IPS + 5),
        ("body_bytes", MAX_PUBLIC_IPS + 4),
        ("over_limit", MAX_PUBLIC_IPS + 1),
        ("rejected", MAX_PUBLIC_IPS + 1),
    ] {
        assert!(rows.contains(&format!(
            r#"proofmesh_query_{metric}_total{{kind="public",member="",route="cluster_live"}} {count}"#
        ).as_str()));
    }
    assert!(!metrics.contains("192.0.2."));
}

#[test]
fn delayed_public_stream_frame_after_ip_eviction_is_still_charged() {
    let traffic = Traffic::new(TrafficConfig::default());
    let mut ledger = traffic.ledger.lock().unwrap();
    let now = Instant::now();
    let (stream, _, admitted) = ledger.charge(public_ip(0), Query::LIVE, None, now, 1);
    assert!(admitted);
    for index in 1..MAX_PUBLIC_IPS {
        ledger.charge(public_ip(index), Query::LIVE, Some(0), now, 1);
    }
    let later = now + PUBLIC_IDLE;
    ledger.charge(public_ip(MAX_PUBLIC_IPS), Query::LIVE, Some(0), later, 61);
    assert!(!ledger.members.contains_key(&stream));
    ledger.record_frame(&stream, Query::LIVE, 512, admitted, later, 61);
    assert_eq!(ledger.used, 512);
    assert_eq!(ledger.public_count, 2);
    let bucket = &ledger.members[&stream].bytes;
    assert_eq!(bucket.tokens, bucket.capacity - 512.0);
}
