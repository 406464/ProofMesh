//! End-to-end authentication and storage with a controlled admission delay.
//! Only the external Lean verdict is simulated. Each mutation commits on a
//! second PG connection before the corresponding verification returns.
use super::presence_pg::{mcp, send};
use super::run_with_pg_pool;
use crate::wiring::{HostMcpService, HostPlannerService, UnwiredReadService};
use async_trait::async_trait;
use axum::{http::StatusCode, Router};
use pm_data::{PgPoolHandle, PgRepositories};
use pm_domain::{CreateTaskDbParams, DomainError, PublicVerificationJobRecord};
use pm_router::{build_router, AppState, RouteGroup};
use pm_service::auth::{sha256_bearer, AuthService, Credentials, StaticMember, StaticTokenConfig};
use pm_service::mcp::{McpConfig, RepositoryPlannerTools};
use pm_service::planner::{generate_entity_id, AdmissionMode, AdmissionPolicy};
use pm_service::verifier::{
    AdmissionProbe, ExternalVerifierRuntime, McpDecompositionDispatchInput,
    McpDecompositionOutcome, McpProofDispatchInput,
};
use pm_service::{AdminSettingsService, McpService, PlannerWriteService};
use serde_json::json;
use std::{sync::Arc, time::Duration};

struct DelayedProbe {
    pool: PgPoolHandle,
    at: AdmissionProbe,
    action: &'static str,
}

#[async_trait]
impl ExternalVerifierRuntime for DelayedProbe {
    async fn verify_task_admission(
        &self,
        task: &CreateTaskDbParams,
        creator: Option<&str>,
        probe: AdmissionProbe,
        _: Duration,
    ) -> Result<bool, DomainError> {
        assert_eq!(creator, Some("Ada"));
        assert_eq!(task.owner_planner.as_deref(), creator);
        if probe == self.at {
            let result = sqlx::query(self.action)
                .execute(self.pool.pool())
                .await
                .unwrap();
            assert_eq!(result.rows_affected(), 1);
        }
        Ok(probe == AdmissionProbe::WellFormed)
    }
    async fn dispatch_mcp_proof(
        &self,
        _: McpProofDispatchInput,
    ) -> Result<PublicVerificationJobRecord, DomainError> {
        unreachable!()
    }
    async fn dispatch_mcp_decomposition(
        &self,
        _: McpDecompositionDispatchInput,
    ) -> Result<McpDecompositionOutcome, DomainError> {
        unreachable!()
    }
    async fn poll_mcp_job(
        &self,
        _: &str,
        _: f64,
    ) -> Result<Option<PublicVerificationJobRecord>, DomainError> {
        unreachable!()
    }
}

fn app(
    repo: PgRepositories,
    auth: Arc<AuthService<PgRepositories>>,
    probe: Option<DelayedProbe>,
) -> Router {
    let mut tools = RepositoryPlannerTools::new(repo.clone(), "lean");
    let mut planner = PlannerWriteService::new(repo.clone());
    if let Some(probe) = probe {
        let policy = if probe.at == AdmissionProbe::WellFormed {
            AdmissionPolicy::default() // a prelude forces the first probe even when off
        } else {
            AdmissionPolicy {
                well_formedness: AdmissionMode::Enforce,
                auto_proof: AdmissionMode::Enforce,
            }
        };
        let probe = Arc::new(probe);
        tools = tools
            .with_admission_policy(policy)
            .with_external_verifier(probe.clone());
        planner = planner
            .with_admission_policy(policy)
            .with_external_verifier(probe);
    }
    let mcp = HostMcpService::new(
        auth.clone(),
        Arc::new(McpService::new(
            repo.clone(),
            McpConfig::default().with_planner_tools(Arc::new(tools)),
        )),
        Arc::new(AdminSettingsService::new(repo, true)),
    );
    let http = HostPlannerService::new(auth, Arc::new(planner), "lean");
    build_router(
        AppState::new(Arc::new(UnwiredReadService))
            .with_routes([RouteGroup::Mcp, RouteGroup::Planner].into_iter().collect())
            .with_mcp_service(Some(Arc::new(mcp)))
            .with_planner_service(Some(Arc::new(http))),
    )
}

async fn create(
    router: &Router,
    bearer: &str,
    name: &str,
    use_mcp: bool,
    prelude: bool,
    allowed: bool,
) {
    let mut task = json!({"task_id":name,"root_node_id":format!("root_{name}"),"module_name":format!("Demo.{name}"),
        "frozen_statement":"∀ n m : Nat, n * m = m * n", "imports":["Init"]});
    if prelude {
        task["shared_prelude"] = json!("def sample := 1");
    }
    if use_mcp {
        task["action"] = json!("create");
        let (status, reply) = mcp(
            router,
            bearer,
            "tools/call",
            json!({"name":"manage_task","arguments":task}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(reply["result"]["isError"], !allowed, "{name}: {reply}");
        if !allowed {
            assert!(
                reply.to_string().contains("authority changed")
                    || reply.to_string().contains("planner role required"),
                "{name}: {reply}"
            );
        }
    } else {
        let (status, _, reply) =
            send(router, "POST", "/api/tasks", Some(bearer), Some(task), &[]).await;
        assert_eq!(
            status,
            if allowed {
                StatusCode::CREATED
            } else {
                StatusCode::FORBIDDEN
            },
            "{name}: {reply}"
        );
    }
}

#[tokio::test]
async fn task_creation_rechecks_after_lean_admission_pg() {
    run_with_pg_pool("pm_task_recheck", exercise_credentials).await;
}

async fn exercise_credentials(pool: PgPoolHandle, _: pm_data::PgPoolConfig) {
    let repo = PgRepositories::new(pool.clone());
    let static_id = generate_entity_id("fixture").unwrap();
    let tokens = StaticTokenConfig {
        github_login: true,
        members: [(
            static_id.clone(),
            StaticMember {
                member_id: "Static".into(),
                roles: vec!["planner".into()],
            },
        )]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    let auth = Arc::new(AuthService::new(repo.clone(), tokens));
    sqlx::query(
        r#"INSERT INTO github_members(github_id,login,member_id,roles,joined_at)
            VALUES(42,'ada','Ada','["planner"]',1)"#,
    )
    .execute(pool.pool())
    .await
    .unwrap();
    let original = generate_entity_id("pmt").unwrap();
    let spare = generate_entity_id("pmt").unwrap();
    let web = generate_entity_id("pm_web").unwrap();
    for (id, value) in [("pat1", &original), ("pat2", &spare)] {
        sqlx::query(r#"INSERT INTO member_tokens(token_id,token_hash,token_hint,member_id,role,roles,created_at)
                VALUES ($1,$2,'test','Ada','planner','["planner"]',1)"#)
              .bind(id).bind(sha256_bearer(value)).execute(pool.pool()).await.unwrap();
    }
    sqlx::query("INSERT INTO github_sessions(session_hash,github_id,login,expires_at) VALUES($1,42,'ada',extract(epoch FROM clock_timestamp())+600)")
            .bind(sha256_bearer(&web)).execute(pool.pool()).await.unwrap();
    // Neither the bearer nor its digest is visible in Debug.
    for value in [&original, &web] {
        let ctx = auth
            .authenticate_strict(Credentials::Bearer(value), pm_router::now_seconds())
            .await
            .unwrap();
        let display = format!("{ctx:?}");
        assert!(!display.contains(value) && !display.contains(&sha256_bearer(value)));
    }
    let delayed = |at, action| {
        app(
            repo.clone(),
            auth.clone(),
            Some(DelayedProbe {
                pool: pool.clone(),
                at,
                action,
            }),
        )
    };
    let drop_role = delayed(
        AdmissionProbe::Automatic,
        r#"UPDATE github_members SET roles='["prover"]' WHERE github_id=42"#,
    );
    create(&drop_role, &original, "Demoted", false, false, false).await;
    sqlx::query(r#"UPDATE github_members SET roles='["planner"]' WHERE github_id=42"#)
        .execute(pool.pool())
        .await
        .unwrap();

    let revoked = delayed(
        AdmissionProbe::Automatic,
        "UPDATE member_tokens SET revoked_at=2 WHERE token_id='pat1'",
    );
    create(&revoked, &original, "Revoked", true, false, false).await;
    let logout = delayed(
        AdmissionProbe::WellFormed,
        "DELETE FROM github_sessions WHERE github_id=42",
    );
    create(&logout, &web, "LoggedOut", true, true, false).await;

    let clean = app(repo.clone(), auth.clone(), None);
    create(&clean, &spare, "Spare", true, false, true).await;
    let expired = delayed(
        AdmissionProbe::WellFormed,
        "UPDATE member_tokens SET expires_at=2 WHERE token_id='pat2'",
    );
    create(&expired, &spare, "Expired", false, true, false).await;
    create(&clean, &static_id, "Static", false, false, true).await;
    let ids: Vec<String> = sqlx::query_scalar("SELECT task_id FROM tasks ORDER BY task_id")
        .fetch_all(pool.pool())
        .await
        .unwrap();
    assert_eq!(ids, ["Spare", "Static"]);
    let nodes: Vec<String> = sqlx::query_scalar("SELECT node_id FROM nodes ORDER BY node_id")
        .fetch_all(pool.pool())
        .await
        .unwrap();
    assert_eq!(nodes, ["root_Spare", "root_Static"]);
}

// A row lock alone cannot cover the first insertion of a runtime override.
// Force a wait on a connection whose default would retain a pre-lock snapshot.
#[tokio::test]
async fn task_creation_sees_first_disable_after_wait_pg() {
    run_with_pg_pool("pm_task_setting", exercise_first_disable).await;
}

async fn exercise_first_disable(pool: PgPoolHandle, mut config: pm_data::PgPoolConfig) {
    config.max_connections = 1;
    let writer = PgPoolHandle::connect(&config).await.unwrap();
    sqlx::query("SET default_transaction_isolation = 'repeatable read'")
        .execute(writer.pool())
        .await
        .unwrap();
    let repo = PgRepositories::new(writer.clone());
    let static_id = generate_entity_id("fixture").unwrap();
    let auth = Arc::new(AuthService::new(
        repo.clone(),
        StaticTokenConfig {
            members: [(
                static_id.clone(),
                StaticMember {
                    member_id: "Static".into(),
                    roles: vec!["planner".into()],
                },
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        },
    ));
    let router = app(repo, auth, None);
    let mut guard = pool.begin_read_write().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('pm_task_creation_switch'),hashtext(current_schema()))")
            .execute(&mut *guard).await.unwrap();
    sqlx::query("INSERT INTO runtime_settings(name,value,version) VALUES('planner_can_create_tasks','false',1)")
            .execute(&mut *guard).await.unwrap();
    let request = tokio::task::spawn_local(async move {
        create(&router, &static_id, "Waiting", false, false, false).await;
    });
    tokio::time::timeout(Duration::from_secs(10),async {
            loop {
                let waiting:bool=sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM pg_locks WHERE NOT granted AND pg_backend_pid()=ANY(pg_blocking_pids(pid)))"
                ).fetch_one(&mut *guard).await.unwrap();
                if waiting {break;}
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("task creation did not wait on setting transaction");
    guard.commit().await.unwrap();
    request.await.unwrap();
    let roots: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks")
        .fetch_one(pool.pool())
        .await
        .unwrap();
    assert_eq!(roots, 0);
    writer.close().await;
}
