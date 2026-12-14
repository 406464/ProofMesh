//! Backoff closed-loop coverage for the goldbach sync discovery loop.
//! Review P1 on #733: the loop must honor the upstream `retry_after`, the
//! wired reader must surface a 429 instead of flattening it, and the loop
//! body needs tests.

use pm_data::{PgPoolConfig, PgPoolHandle};
use pm_host::host_sync::Reader;
use pm_service::goldbach::catalogue::ReadError;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

struct MockReader {
    calls: Arc<AtomicUsize>,
    rate_limit_until: f64,
}

#[async_trait::async_trait]
impl Reader for MockReader {
    async fn catalogue(&self) -> Result<Value, ReadError> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if call == 0 {
            return Err(ReadError::RateLimited(self.rate_limit_until));
        }
        Ok(json!({"gaps": []}))
    }
    async fn detail(&self, _id: &str) -> Result<Value, ReadError> {
        Err(ReadError::Unavailable)
    }
}

#[test]
fn rate_limit_hint_surfaces_the_retry_window() {
    assert_eq!(
        pm_host::gateway_status::rate_limit_hint(b"HTTP 429 Too Many Requests\nRetry-After: 120\n"),
        Some(120)
    );
    assert_eq!(
        pm_host::gateway_status::rate_limit_hint(b"error: 429 rate limited"),
        Some(60)
    );
    assert_eq!(
        pm_host::gateway_status::rate_limit_hint(b"retry after 0 seconds"),
        None
    );
    assert_eq!(
        pm_host::gateway_status::rate_limit_hint(b"HTTP 429 retry after 30"),
        Some(30)
    );
}

#[tokio::test]
async fn sync_scan_loop_honors_upstream_retry_window() {
    let Ok(dsn) = std::env::var("PROOFMESH_DATABASE_URL") else {
        assert_ne!(
            std::env::var("PROOFMESH_REQUIRE_PG_TEST").as_deref(),
            Ok("1")
        );
        return;
    };
    let schema = format!(
        "pm_syncback_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let admin = PgPoolHandle::connect(&PgPoolConfig::new(&dsn))
        .await
        .unwrap();
    pm_data::ensure_migration_schema(&admin, &schema)
        .await
        .unwrap();
    let pool = PgPoolHandle::connect(&PgPoolConfig::new(dsn).with_schema(&schema))
        .await
        .unwrap();
    pm_data::apply_schema_migrations(
        &pool,
        &pm_data::load_schema_bundle().unwrap(),
        pm_router::now_seconds(),
    )
    .await
    .unwrap();

    let until = pm_router::now_seconds() + 100.;
    let reader = MockReader {
        calls: Arc::new(AtomicUsize::new(0)),
        rate_limit_until: until,
    };
    // First tick: upstream 429 -> the loop adopts the retry window as backoff.
    let backoff =
        crate::background::goldbach_sync_scan_once(&pool, &reader, until - 99., 0., &[]).await;
    assert_eq!(backoff, until);
    assert_eq!(reader.calls.load(Ordering::SeqCst), 1);
    // The window is persisted: a restarted process seeds its backoff from here.
    assert_eq!(
        pm_data::goldbach_sync::scan::goldbach_sync_health_retry_after(&pool).await,
        until
    );
    // Tick inside the window: skipped, no extra catalogue call.
    let backoff =
        crate::background::goldbach_sync_scan_once(&pool, &reader, until - 50., backoff, &[]).await;
    assert_eq!(backoff, until);
    assert_eq!(reader.calls.load(Ordering::SeqCst), 1);
    // After the window: scan again and clear the backoff.
    let backoff =
        crate::background::goldbach_sync_scan_once(&pool, &reader, until + 1., backoff, &[]).await;
    assert_eq!(backoff, 0.);
    assert_eq!(reader.calls.load(Ordering::SeqCst), 2);

    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(admin.pool())
        .await
        .unwrap();
    admin.close().await;
    pool.close().await;
}
