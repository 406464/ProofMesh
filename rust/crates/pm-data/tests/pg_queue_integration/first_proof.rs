//! Exercise first-proof escrow through the real PostgreSQL queue and settlement paths (#1476).
use super::*;
use pm_data::{ClusterRepository, PlannerWriteRepository, TaskRepository};
use pm_domain::{DomainError, PlannerActor, ReplanPreflightRequest, SetNodeRoutingDbParams};

async fn set_first_proof(f: &QueueCasFixture, key: &str, enabled: bool) {
    sqlx::query(
        "INSERT INTO runtime_settings(name,value,version) VALUES ($1,$2,1)
         ON CONFLICT (name) DO UPDATE SET value=EXCLUDED.value, version=runtime_settings.version+1",
    )
    .bind(key)
    .bind(enabled.to_string())
    .execute(f.pool.pool())
    .await
    .unwrap();
}

async fn request(f: &QueueCasFixture) -> CommitDecompositionRequest {
    set_first_proof(f, "split_first_proof_enabled", true).await;
    legacy_request(f).await
}

async fn legacy_request(f: &QueueCasFixture) -> CommitDecompositionRequest {
    f.insert_task("t").await;
    f.insert_open_node("t", "p").await;
    sqlx::query(
        "INSERT INTO nodes(task_id,node_id,statement,imports,status,verified_body)
         VALUES ('t','s','2 < 5','[]','VERIFIED','by decide')",
    )
    .execute(f.pool.pool())
    .await
    .unwrap();
    let lease = f.claim("p", "Ada:1", "Ada", 100.).await;
    CommitDecompositionRequest {
        operation: "submit_refinement".into(),
        parent_node_id: "p".into(),
        agent_id: "Ada:1".into(),
        member_key: "Ada".into(),
        authenticated_member: Some("Ada".into()),
        lease_epoch: Some(lease.lease_epoch),
        expected_version: Some(lease.version),
        glue_proof: "by trivial".into(),
        children: [
            ("a", "∀ n : Nat, n * 2 = n + n"),
            ("b", "∀ n : Nat, n ≤ n ^ 2"),
            ("c", "∀ n : Nat, n % 2 < 2"),
        ]
        .into_iter()
        .map(|(id, statement)| ChildNodeSpec {
            node_id: id.into(),
            statement: statement.into(),
            difficulty: "normal".into(),
            ..Default::default()
        })
        .collect(),
        shared_child_ids: vec!["s".into()],
        keep_child_id: Some("b".into()),
        keep_fallback: "rollback".into(),
        lease_ttl_seconds: 600.,
        submission_id: Some("split".into()),
        request_digest: Some("a".repeat(64)),
        now: 110.,
        ..Default::default()
    }
}

async fn decompose(
    f: &QueueCasFixture,
    req: &CommitDecompositionRequest,
) -> pm_domain::ClaimedNodeLease {
    f.repo
        .commit_decomposition(req)
        .await
        .unwrap()
        .kept_claim
        .unwrap()
}

fn final_job(kept: &pm_domain::ClaimedNodeLease) -> CreateExternalVerificationJobRequest {
    external_reserve_req(
        "submit_proof",
        &format!("vj_{:032x}", 1476),
        "b",
        "t",
        "Ada:1",
        "Ada",
        kept.lease_epoch,
        kept.version,
        "final",
        121.,
    )
}

async fn status(f: &QueueCasFixture, id: &str) -> String {
    sqlx::query_scalar("SELECT status FROM nodes WHERE node_id=$1")
        .bind(id)
        .fetch_one(f.pool.pool())
        .await
        .unwrap()
}

async fn assert_unpaid(f: &QueueCasFixture) {
    let clean: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS(SELECT FROM points_claim_outbox WHERE task_id='t')
            AND NOT EXISTS(SELECT FROM points_decomposition_evidence WHERE parent_node_id='p')",
    )
    .fetch_one(f.pool.pool())
    .await
    .unwrap();
    assert!(clean, "pending or discarded first proof issued a claim");
}

async fn assert_activated_once(f: &QueueCasFixture) {
    let issued: (i64, i64, bool) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE claim_type='DECOMP_ACCEPTED' AND source_leaf=''),
                count(*) FILTER (WHERE claim_type='PROOF_SOLVED'),
                min(event_id) FILTER (WHERE claim_type='DECOMP_ACCEPTED' AND source_leaf='')
                   < min(event_id) FILTER (WHERE claim_type='PROOF_SOLVED')
         FROM points_claim_outbox WHERE task_id='t' AND member_id='Ada'",
    )
    .fetch_one(f.pool.pool())
    .await
    .unwrap();
    assert_eq!(issued, (1, 1, true));
}

async fn assert_unavailable(f: &QueueCasFixture, node_id: &str, now: f64) {
    let direct = ClaimNodeRequest {
        node_id: node_id.into(),
        agent_id: "Bob:1".into(),
        member_key: "Bob".into(),
        lease_ttl_seconds: 60.,
        now,
        ..Default::default()
    };
    assert!(matches!(
        f.repo.claim_node(&direct, &|_| false).await,
        Err(DataError::Conflict(_))
    ));
    let ranked = ClaimNextNodeRequest {
        agent_id: direct.agent_id,
        member_key: direct.member_key,
        candidates: vec![pm_domain::ClaimCandidate {
            node_id: node_id.into(),
            version: 1,
        }],
        lease_ttl_seconds: 60.,
        now,
        ..Default::default()
    };
    assert!(f.repo.claim_next_node(&ranked).await.unwrap().is_none());
}

// Check both the public queue projection and the ranking input used by automatic claims.
async fn assert_dispatch(f: &QueueCasFixture, now: f64, expected: &[&str]) {
    for preview in [false, true] {
        let batch = f
            .repo
            .dispatch_read_batch(&["t".into()], now, preview, true)
            .await
            .unwrap();
        let mut ids: Vec<_> = batch.nodes["t"]
            .iter()
            .filter(|n| n.status == "OPEN")
            .map(|n| n.node_id.as_str())
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, expected, "preview={preview}");
    }
    let listed = f.repo.list_open_nodes("t", now).await.unwrap();
    let mut ids: Vec<_> = listed.iter().map(|n| n.node_id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, expected);
}

#[tokio::test]
async fn first_proof_defaults_off_and_task_overrides_global_in_both_directions() {
    let Some(f) = queue_cas_fixture("pm_first_opt_in", 4).await else {
        return;
    };
    let mut req = legacy_request(&f).await;
    req.keep_child_id = None;
    assert!(!f.repo.preflight_first_proof(&req).await.unwrap());
    set_first_proof(&f, "split_observe_enabled:t", true).await;
    assert!(!f.repo.preflight_first_proof(&req).await.unwrap());
    set_first_proof(&f, "split_first_proof_enabled:other", true).await;
    assert!(!f.repo.preflight_first_proof(&req).await.unwrap());
    set_first_proof(&f, "split_first_proof_enabled", false).await;
    set_first_proof(&f, "split_first_proof_enabled:t", true).await;
    let rejection = f.repo.preflight_first_proof(&req).await;
    assert!(matches!(rejection, Err(DataError::Conflict(m)) if m.contains("FIRST_PROOF_REQUIRED")));
    let rejection = f.repo.commit_decomposition(&req).await;
    assert!(matches!(rejection, Err(DataError::Conflict(m)) if m.contains("FIRST_PROOF_REQUIRED")));
    set_first_proof(&f, "split_first_proof_enabled", true).await;
    set_first_proof(&f, "split_first_proof_enabled:t", false).await;
    assert!(!f.repo.preflight_first_proof(&req).await.unwrap());
    let split = f.repo.commit_decomposition(&req).await.unwrap();
    assert!(split.kept_claim.is_none());
    assert_dispatch(&f, 120., &["a", "b", "c"]).await;
    f.cleanup().await;
}

#[tokio::test]
async fn missing_or_chore_keep_rolls_back_before_any_children_become_visible() {
    let Some(f) = queue_cas_fixture("pm_first_guard", 4).await else {
        return;
    };
    let baseline = request(&f).await;
    for (keep, pure_shared) in [(None, false), (Some("b"), false), (None, true)] {
        let mut req = baseline.clone();
        req.keep_child_id = keep.map(str::to_owned);
        if keep.is_some() {
            req.children[1].difficulty = "chore".into();
        }
        if pure_shared {
            req.children.clear();
        }
        let err = f
            .repo
            .commit_decomposition(&req)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("keep_child_id") || err.contains("FIRST_PROOF"),
            "{err}"
        );
        assert_eq!(status(&f, "p").await, "LEASED");
        let clean: bool = sqlx::query_scalar(
            "SELECT NOT EXISTS (SELECT FROM nodes WHERE parent_node_id='p')
             AND NOT EXISTS (SELECT FROM first_proof_batches)
             AND NOT EXISTS (SELECT FROM submission_receipts)",
        )
        .fetch_one(f.pool.pool())
        .await
        .unwrap();
        assert!(clean);
    }
    f.cleanup().await;
}

#[tokio::test]
async fn pending_batch_cannot_be_replanned_downgraded_or_recursively_split() {
    let Some(f) = queue_cas_fixture("pm_first_pending", 4).await else {
        return;
    };
    let mut req = request(&f).await;
    let kept = decompose(&f, &req).await;
    set_first_proof(&f, "split_first_proof_enabled", false).await;
    let preflight = ReplanPreflightRequest {
        target_node_id: "p".into(),
        expected_version: Some(1),
        keep_children: vec![],
        shared_child_ids: vec!["s".into()],
        children: vec![],
        operation: "replan_node".into(),
        glue_proof: "by trivial".into(),
        glue_helpers: String::new(),
    };
    let rejection = f.repo.preflight_replan(&preflight).await;
    assert!(
        matches!(&rejection, Err(DataError::Conflict(m)) if m.contains("FIRST_PROOF_PENDING")),
        "{rejection:?}"
    );
    let routing = SetNodeRoutingDbParams {
        actor: PlannerActor {
            role: "admin".into(),
            member_id: Some("Admin".into()),
        },
        node_id: "b".into(),
        difficulty: Some("chore".into()),
        min_tier: None,
        preferred_tier: None,
    };
    let rejection = f.repo.set_node_routing(&routing).await;
    assert!(
        matches!(&rejection, Err(DomainError::Conflict(m)) if m.contains("FIRST_PROOF_PENDING")),
        "{rejection:?}"
    );
    req.parent_node_id = kept.node_id;
    req.expected_version = Some(kept.version);
    req.lease_epoch = Some(kept.lease_epoch);
    req.children.clear();
    req.keep_child_id = None;
    req.submission_id = Some("again".into());
    req.now = 120.;
    let rejection = f.repo.commit_decomposition(&req).await;
    assert!(
        matches!(&rejection, Err(DataError::Conflict(m)) if m.contains("FIRST_PROOF_PENDING")),
        "{rejection:?}"
    );
    assert_eq!(status(&f, "b").await, "LEASED");
    assert_dispatch(&f, 121., &[]).await;
    f.cleanup().await;
}

#[tokio::test]
async fn only_successful_first_proof_settlement_publishes_the_siblings() {
    let Some(mut f) = queue_cas_fixture("pm_first_settle", 4).await else {
        return;
    };
    f.repo = f.repo.clone().with_points_startup_mode("microservice");
    let req = request(&f).await;
    let split = f.repo.commit_decomposition(&req).await.unwrap();
    let kept = split.kept_claim.unwrap();
    set_first_proof(&f, "split_first_proof_enabled", false).await;
    assert_eq!(kept.node_id, "b");
    assert_eq!(kept.claimed_by, "Ada:1");
    assert!(f.repo.commit_decomposition(&req).await.unwrap().replayed);
    assert_unpaid(&f).await;
    for id in ["a", "c"] {
        assert_eq!(status(&f, id).await, "STAGED");
        assert_unavailable(&f, id, 120.).await;
    }
    assert_eq!(status(&f, "s").await, "VERIFIED");
    assert_dispatch(&f, 120., &[]).await;
    let overview = f.repo.tree_overview("t", 120., false, false).await.unwrap();
    assert_eq!(overview.counts["ALL"], 5);
    assert_eq!(overview.counts["STAGED"], 2);
    assert_eq!(overview.counts["OPEN"], 0);
    assert_eq!(overview.task.open_nodes, 0);
    let query = pm_domain::TreePageQuery {
        status: "STAGED".into(),
        limit: 1,
        parent_node_id: None,
        q: String::new(),
        after: None,
    };
    let (page, cursor) = f
        .repo
        .tree_page("t", 120., false, &query, None)
        .await
        .unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].node.node_id, "a");
    let cursor = cursor.unwrap();
    let (next, end) = f
        .repo
        .tree_page("t", 120., false, &query, Some(&cursor))
        .await
        .unwrap();
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].node.node_id, "c");
    assert!(end.is_none());
    let job = final_job(&kept);
    let record = f.repo.reserve_external_job(&job).await.unwrap().record;
    assert_eq!(status(&f, "b").await, "VERIFYING");
    assert_dispatch(&f, 122., &[]).await;
    let proof = verified_req(
        "b",
        "Ada:1",
        "Ada",
        kept.lease_epoch,
        kept.version,
        "final",
        &record.request_digest,
        123.,
    );
    let settle = || {
        f.repo.commit_verified_proof_and_complete_job(
            &proof,
            &job.job_id,
            "final",
            Some("worker-1"),
            124.,
        )
    };

    // Even a failure at the very last job update must roll back activation.
    sqlx::raw_sql(
        "CREATE FUNCTION fail_final() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'injected job failure'; END $$;
         CREATE TRIGGER fail_final BEFORE UPDATE ON external_verification_jobs
         FOR EACH ROW EXECUTE FUNCTION fail_final()",
    )
    .execute(f.pool.pool())
    .await
    .unwrap();
    assert!(settle().await.is_err());
    assert_unpaid(&f).await;
    assert_eq!(status(&f, "b").await, "VERIFYING");
    assert_eq!(status(&f, "a").await, "STAGED");
    assert_dispatch(&f, 125., &[]).await;
    sqlx::query("DROP TRIGGER fail_final ON external_verification_jobs")
        .execute(f.pool.pool())
        .await
        .unwrap();
    let done = settle().await.unwrap();
    assert!(!done.pending);
    assert_eq!(status(&f, "b").await, "VERIFIED");
    assert_dispatch(&f, 126., &["a", "c"]).await;
    let overview = f.repo.tree_overview("t", 126., false, false).await.unwrap();
    assert!(!overview.counts.contains_key("STAGED"));
    assert_eq!(overview.counts["OPEN"], 2);
    let (page, _) = f
        .repo
        .tree_page("t", 126., false, &query, None)
        .await
        .unwrap();
    assert!(page.is_empty());
    assert!(matches!(
        f.repo
            .tree_page("t", 126., false, &query, Some(&cursor))
            .await,
        Err(DataError::Conflict(_))
    ));
    assert_eq!(f.merge_version("t").await, 0);
    let sibling = f.claim("c", "Bob:1", "Bob", 127.).await;
    assert_eq!(sibling.node_id, "c");
    assert_eq!(settle().await.unwrap(), done);
    assert_activated_once(&f).await;
    assert_eq!(status(&f, "c").await, "LEASED");
    f.cleanup().await;
}

async fn assert_rollback(f: &QueueCasFixture, now: f64) {
    for id in ["a", "b", "c"] {
        assert_eq!(status(f, id).await, "PRUNED");
    }
    let clean: bool = sqlx::query_scalar(
        r#"SELECT EXISTS (SELECT FROM nodes WHERE node_id='p' AND status='OPEN'
               AND imports::jsonb='["Mathlib"]'::jsonb AND glue_proof IS NULL AND claimed_by IS NULL
               AND split_author_member IS NULL)
           AND NOT EXISTS (SELECT FROM node_edges WHERE parent_id='p')
           AND NOT EXISTS (SELECT FROM first_proof_batches)"#,
    )
    .fetch_one(f.pool.pool())
    .await
    .unwrap();
    assert!(clean);
    assert_eq!(status(f, "s").await, "VERIFIED");
    assert_eq!(f.session_tokens("p", 1).await.0, "RELEASED");
    assert_dispatch(f, now, &["p"]).await;
    let lease = f.claim("p", "Bob:1", "Bob", now).await;
    assert!(lease.lease_epoch > 1);
}

#[tokio::test]
async fn voluntary_release_keeps_checkpoint_and_reopens_original_parent_only() {
    let Some(mut f) = queue_cas_fixture("pm_first_release", 4).await else {
        return;
    };
    f.repo = f.repo.clone().with_points_startup_mode("microservice");
    let req = request(&f).await;
    sqlx::query("UPDATE nodes SET settlement_mode='microservice' WHERE node_id='p'")
        .execute(f.pool.pool())
        .await
        .unwrap();
    let kept = decompose(&f, &req).await;
    set_first_proof(&f, "split_first_proof_enabled", false).await;
    f.repo
        .save_checkpoint(&SaveCheckpointRequest {
            node_id: "b".into(),
            agent_id: "Ada:1".into(),
            member_key: "Ada".into(),
            lease_epoch: Some(kept.lease_epoch),
            checkpoint_code: "by simp".into(),
            release: true,
            now: 120.,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_rollback(&f, 121.).await;
    assert_unpaid(&f).await;
    let current: i32 = sqlx::query_scalar("SELECT version FROM nodes WHERE node_id='p'")
        .fetch_one(f.pool.pool())
        .await
        .unwrap();
    assert_eq!(current, req.expected_version.unwrap() + 1);
    let draft: String = sqlx::query_scalar("SELECT draft_checkpoint FROM nodes WHERE node_id='b'")
        .fetch_one(f.pool.pool())
        .await
        .unwrap();
    assert_eq!(draft, "by simp");
    f.cleanup().await;
}

async fn assert_retained_search(f: &QueueCasFixture, now: f64, query: &pm_domain::TreePageQuery) {
    // The retained child is also the middle cursor anchor. Its stored status
    // can be OPEN or an expired LEASED while the batch still owns it.
    let paged = pm_domain::TreePageQuery {
        limit: 1,
        ..query.clone()
    };
    let mut cursor = None;
    for id in ["a", "b", "c"] {
        let (page, next) = f
            .repo
            .tree_page("t", now, false, &paged, cursor.as_ref())
            .await
            .unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].node.node_id, id);
        assert_eq!(next.is_some(), id != "c");
        cursor = next;
    }
    for (status, text) in [
        ("OPEN", ""),
        ("LEASED", ""),
        ("ALL", "OPEN"),
        ("ALL", "Ada:1"),
    ] {
        let search = pm_domain::TreePageQuery {
            status: status.into(),
            q: text.into(),
            ..query.clone()
        };
        let (rows, _) = f
            .repo
            .tree_page("t", now, false, &search, None)
            .await
            .unwrap();
        assert!(
            rows.iter().all(|row| row.node.node_id != "b"),
            "{status}/{text}"
        );
    }
}

async fn assert_retained_catalogue(f: &QueueCasFixture, now: f64) {
    let filter = pm_domain::TaskListFilter::default();
    let catalog = pm_domain::CatalogQuery::parse(&[
        ("view".into(), "catalog".into()),
        ("status".into(), "ACTIVE".into()),
    ])
    .unwrap();
    let ((filtered, _, _), total, counts) = f
        .repo
        .task_catalogue_filtered_page(now, &filter, &catalog)
        .await
        .unwrap();
    assert_eq!(total, 1);
    let ((search, _, _), search_counts) = f
        .repo
        .task_catalogue_for_search(now, &filter)
        .await
        .unwrap();
    assert_eq!(counts, search_counts);
    assert_eq!(counts.unwrap().attention, 0);
    let attention = pm_domain::CatalogQuery {
        attention: true,
        ..catalog
    };
    let ((flagged, _, _), matches, _) = f
        .repo
        .task_catalogue_filtered_page(now, &filter, &attention)
        .await
        .unwrap();
    assert_eq!(matches, 0);
    assert!(flagged.is_empty());
    for tasks in [filtered, search] {
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].task_id, "t");
        assert_eq!(tasks[0].open_nodes, 0);
        assert_eq!(tasks[0].leased_nodes, 0);
    }
}

#[tokio::test]
async fn retained_nodes_stay_staged_until_the_reclaimer_rolls_back() {
    use pm_data::McpReadRepository;

    for force in [true, false] {
        let Some(f) = queue_cas_fixture("pm_first_held", 4).await else {
            return;
        };
        let req = request(&f).await;
        let kept = decompose(&f, &req).await;
        let now = if force {
            let admin = PlannerActor {
                role: "admin".into(),
                member_id: Some("Admin".into()),
            };
            let release = f
                .repo
                .force_release_node(&admin, "b", "test", Some(kept.lease_epoch), 120.)
                .await
                .unwrap();
            assert_eq!(release.status, "STAGED");
            assert_eq!(status(&f, "b").await, "OPEN");
            121.
        } else {
            // Detail has no caller clock. Confirm a live lease stays visible
            // against PostgreSQL time before restoring the fixture expiry.
            sqlx::query("UPDATE nodes SET lease_expires_at=extract(epoch FROM statement_timestamp())+3600 WHERE node_id='b'")
                .execute(f.pool.pool()).await.unwrap();
            assert_eq!(
                f.repo.node_detail("t", "b").await.unwrap().unwrap().status,
                "LEASED"
            );
            sqlx::query("UPDATE nodes SET lease_expires_at=$1 WHERE node_id='b'")
                .bind(kept.lease_expires_at)
                .execute(f.pool.pool())
                .await
                .unwrap();
            kept.lease_expires_at + 1.
        };
        assert_eq!(
            f.repo.node_detail("t", "b").await.unwrap().unwrap().status,
            "STAGED"
        );

        let lease = f
            .repo
            .get_lease_status("b", None, now)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(lease.status, "STAGED");
        assert!(lease.claimed_by.is_none());
        let overview = f.repo.tree_overview("t", now, false, false).await.unwrap();
        assert_eq!(overview.counts["STAGED"], 3);
        assert_eq!(overview.counts["OPEN"], 0);
        let query = pm_domain::TreePageQuery {
            status: "STAGED".into(),
            limit: 10,
            parent_node_id: None,
            q: "STAGED".into(),
            after: None,
        };
        let (rows, _) = f
            .repo
            .tree_page("t", now, false, &query, None)
            .await
            .unwrap();
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|row| row.node.status == "STAGED"));
        assert_retained_search(&f, now, &query).await;
        // A paused, retained child is still staged, not an open routing issue.
        sqlx::query("UPDATE nodes SET dispatch_paused=1 WHERE node_id='b'")
            .execute(f.pool.pool())
            .await
            .unwrap();
        assert_retained_catalogue(&f, now).await;
        let summary = f
            .repo
            .task_summaries(now, &Default::default())
            .await
            .unwrap();
        assert_eq!(summary[0].open_nodes, 0);
        assert_eq!(summary[0].leased_nodes, 0);
        let bundle = f
            .repo
            .get_task_overview_bundle("t", now)
            .await
            .unwrap()
            .unwrap();
        assert!(bundle
            .nodes
            .iter()
            .any(|n| n.node_id == "b" && n.status == "STAGED"));
        for nodes in [
            f.repo.editor_nodes("t", now).await.unwrap(),
            f.repo.list_task_nodes("t", now).await.unwrap(),
        ] {
            assert!(nodes
                .iter()
                .any(|n| n.node_id == "b" && n.status == "STAGED"));
        }
        assert_dispatch(&f, now, &[]).await;
        assert_unavailable(&f, "b", now).await;
        assert!(f.repo.reclaim_if_leader(now).await.unwrap().acquired_lock);
        assert_rollback(&f, now + 1.).await;
        f.cleanup().await;
    }
}

#[tokio::test]
async fn both_expired_lease_and_shorter_configured_deadline_reclaim_the_batch() {
    for seconds in [None, Some(120)] {
        let Some(f) = queue_cas_fixture("pm_first_expire", 4).await else {
            return;
        };
        let req = request(&f).await;
        if let Some(limit) = seconds {
            sqlx::query(
                "INSERT INTO runtime_settings(name,value,version) VALUES
                 ('first_proof_window_seconds',$1,1)
                 ON CONFLICT (name) DO UPDATE SET value=EXCLUDED.value, version=runtime_settings.version+1"
            ).bind(limit.to_string()).execute(f.pool.pool()).await.unwrap();
        }
        let kept = decompose(&f, &req).await;
        let expiry: f64 = sqlx::query_scalar("SELECT expires_at FROM first_proof_batches")
            .fetch_one(f.pool.pool())
            .await
            .unwrap();
        assert!((expiry - req.now - f64::from(seconds.unwrap_or(7200))).abs() < 10.);
        let now = kept.lease_expires_at.min(expiry) + 1.;
        // No takeover between deadline and the reclaimer's next run.
        assert_dispatch(&f, now, &[]).await;
        assert_unavailable(&f, "b", now).await;
        let mut lock = f.pool.begin_read_write().await.unwrap();
        sqlx::query("SELECT 1 FROM contribution_sessions WHERE node_id='p' FOR UPDATE")
            .fetch_one(&mut *lock)
            .await
            .unwrap();
        let busy = tokio::time::timeout(Duration::from_secs(5), f.repo.reclaim_if_leader(now))
            .await
            .expect("reclaimer must not wait on a busy first-proof session")
            .unwrap();
        assert_eq!(busy.total_reclaimed(), 0);
        assert_eq!(status(&f, "b").await, "LEASED");
        assert_eq!(status(&f, "a").await, "STAGED");
        lock.rollback().await.unwrap();
        assert!(f.repo.reclaim_if_leader(now).await.unwrap().acquired_lock);
        assert_rollback(&f, now + 1.).await;
        f.cleanup().await;
    }
}

#[tokio::test]
async fn only_authenticated_owner_co_planner_and_admin_can_publish_all_children_immediately() {
    for (admin, statement) in [
        (
            false,
            "UPDATE tasks SET owner_planner='Ada' WHERE task_id='t'",
        ),
        (
            false,
            r#"UPDATE tasks SET owner_planner='Other', co_planners='["Ada"]' WHERE task_id='t'"#,
        ),
        (
            true,
            r#"INSERT INTO github_members(github_id,login,member_id,roles,joined_at)
           VALUES (1,'ada','Ada','["admin"]',1)"#,
        ),
    ] {
        let Some(f) = queue_cas_fixture("pm_first_exempt", 4).await else {
            return;
        };
        let mut req = request(&f).await;
        req.keep_child_id = None;
        sqlx::query(statement).execute(f.pool.pool()).await.unwrap();
        req.authenticated_member = None;
        let err = f
            .repo
            .commit_decomposition(&req)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("keep_child_id") || err.contains("FIRST_PROOF"),
            "{err}"
        );
        req.authenticated_member = Some("Ada".into());
        req.authenticated_admin = admin;
        let split = f.repo.commit_decomposition(&req).await.unwrap();
        assert!(split.kept_claim.is_none());
        assert_dispatch(&f, 120., &["a", "b", "c"]).await;
        f.cleanup().await;
    }
}

#[tokio::test]
async fn restricted_planner_cannot_use_skeleton_fallback_to_open_all_siblings() {
    let Some(f) = queue_cas_fixture("pm_first_restricted", 4).await else {
        return;
    };
    let mut req = request(&f).await;
    sqlx::raw_sql(
        r#"UPDATE tasks SET owner_planner='Ada' WHERE task_id='t';
           INSERT INTO runtime_settings(name,value,version)
           VALUES ('first_proof_restricted_members','["aDA"]',1)
           ON CONFLICT (name) DO UPDATE SET value=EXCLUDED.value, version=runtime_settings.version+1"#,
    ).execute(f.pool.pool()).await.unwrap();
    req.operation = "submit_skeleton".into();
    req.shared_child_ids.clear();
    req.keep_fallback = "open".into();
    let rejection = f.repo.commit_decomposition(&req).await;
    assert!(
        matches!(&rejection, Err(DataError::Conflict(m)) if m.contains("keep_hole")),
        "{rejection:?}"
    );
    req.keep_fallback = "rollback".into();
    let kept = decompose(&f, &req).await;
    assert_eq!(kept.difficulty, "normal");
    assert_eq!(status(&f, "a").await, "STAGED");
    f.cleanup().await;
}

#[tokio::test]
async fn in_flight_final_survives_deadline_and_rejection_discards_the_batch() {
    let Some(f) = queue_cas_fixture("pm_first_fail", 4).await else {
        return;
    };
    let req = request(&f).await;
    let kept = decompose(&f, &req).await;
    let job = final_job(&kept);
    assert!(f.repo.reserve_external_job(&job).await.unwrap().inserted);
    assert!(f.repo.reclaim_if_leader(8000.).await.unwrap().acquired_lock);
    assert_eq!(status(&f, "b").await, "VERIFYING");
    assert_dispatch(&f, 8001., &[]).await;
    let done = f
        .repo
        .complete_external_job(
            &job.job_id,
            &job.verifier_request_json,
            r#"{"ok":false,"compiler_checked":true,"execution_class":"PROOF_REJECTED"}"#,
            false,
            8002.,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(!done.pending);
    assert_eq!(f.session_tokens("b", kept.lease_epoch).await.0, "FAILED");
    assert_rollback(&f, 8003.).await;
    f.cleanup().await;
}

#[tokio::test]
async fn external_split_defers_points_even_when_no_sibling_is_staged() {
    let Some(mut f) = queue_cas_fixture("pm_first_external", 4).await else {
        return;
    };
    f.repo = f.repo.clone().with_points_startup_mode("microservice");
    let mut req = request(&f).await;
    req.children.retain(|c| c.node_id == "b");
    let job = external_reserve_req(
        "submit_refinement",
        &format!("vj_{:032x}", 14760),
        "p",
        "t",
        "Ada:1",
        "Ada",
        1,
        1,
        "split",
        105.,
    );
    req.request_digest = Some(job.request_digest.clone());
    f.repo.reserve_external_job(&job).await.unwrap();
    let split = || {
        f.repo.commit_decomposition_and_complete_job(
            &req,
            &job.job_id,
            &job.verifier_request_json,
            None,
            req.now,
        )
    };
    let done = split().await.unwrap();
    assert!(!done.pending);
    assert_eq!(split().await.unwrap(), done);
    assert_eq!(status(&f, "b").await, "LEASED");
    assert_unpaid(&f).await;
    let proof = verified_req("b", "Ada:1", "Ada", 1, 1, "final", &"b".repeat(64), 124.);
    assert!(!f.repo.commit_verified_proof(&proof).await.unwrap().replayed);
    assert!(f.repo.commit_verified_proof(&proof).await.unwrap().replayed);
    assert_activated_once(&f).await;
    f.cleanup().await;
}
