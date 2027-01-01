use super::*;
use pm_data::DataError;

#[cfg(target_os = "linux")]
mod single_host_background {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::sync::atomic::AtomicUsize;
    use tokio::sync::oneshot;

    fn begin(
        gate: &BackgroundWriters,
        shutdown: &watch::Receiver<bool>,
        count: &Arc<AtomicUsize>,
    ) -> JoinHandle<()> {
        let count = count.clone();
        let mut stop = shutdown.clone();
        gate.spawn(shutdown.clone(), async move {
            count.fetch_add(1, Ordering::SeqCst);
            let _ = stop.changed().await;
        })
    }

    #[tokio::test(start_paused = true)]
    async fn cluster_handoff_waits_for_last_draining_writer_and_starts_all_lanes() {
        let lock = tempfile::NamedTempFile::new().unwrap();
        let active = BackgroundWriters::open(Some(lock.path())).unwrap();
        let standby = BackgroundWriters::open(Some(lock.path())).unwrap();
        let (tx, rx) = watch::channel(false);
        let (next_tx, next_rx) = watch::channel(false);
        let (drain, drained) = oneshot::channel();
        let current = Arc::new(AtomicUsize::new(0));
        let next = Arc::new(AtomicUsize::new(0));
        let first = begin(&active, &rx, &current);
        let last = active.spawn(rx.clone(), async move { drained.await.unwrap() });
        let lanes: Vec<_> = (0..3).map(|_| begin(&standby, &next_rx, &next)).collect();
        drop((active, standby));
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(current.load(Ordering::SeqCst), 1);
        assert_eq!(next.load(Ordering::SeqCst), 0);
        tx.send(true).unwrap();
        first.await.unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(next.load(Ordering::SeqCst), 0);
        drain.send(()).unwrap();
        last.await.unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(next.load(Ordering::SeqCst), 3);
        next_tx.send(true).unwrap();
        for lane in lanes {
            lane.await.unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn rollback_cancels_queued_standby_before_it_can_write() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let active = BackgroundWriters::open(Some(file.path())).unwrap();
        let standby = BackgroundWriters::open(Some(file.path())).unwrap();
        let (tx, rx) = watch::channel(false);
        let count = Arc::new(AtomicUsize::new(0));
        let queued = begin(&standby, &rx, &count);
        tokio::time::sleep(Duration::from_millis(400)).await;
        tx.send(true).unwrap();
        drop(active);
        tokio::time::timeout(Duration::from_millis(1), queued)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn replacing_waiters_lock_inode_does_not_activate_a_stale_slot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shared");
        std::fs::write(&path, []).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        // Isolate inode replacement from the invoking account’s umask.
        let active = BackgroundWriters::open(Some(&path)).unwrap();
        let standby = BackgroundWriters::open(Some(&path)).unwrap();
        let (tx, rx) = watch::channel(false);
        let count = Arc::new(AtomicUsize::new(0));
        let queued = begin(&standby, &rx, &count);
        tokio::time::sleep(Duration::from_millis(200)).await;
        std::fs::rename(&path, dir.path().join("old")).unwrap();
        std::fs::write(&path, []).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        drop(active);
        tokio::time::sleep(Duration::from_secs(6)).await;
        tx.send(true).unwrap();
        queued.await.unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn rejects_unprovisioned_aliased_or_unsafe_lock_files_without_modifying_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shared");
        let rejected = |p: &std::path::Path| assert!(BackgroundWriters::open(Some(p)).is_err());
        rejected(dir.path());
        rejected(&path);
        assert!(!path.exists());
        std::fs::write(&path, b"other file").unwrap();
        rejected(&path);
        assert_eq!(std::fs::read(&path).unwrap(), b"other file");
        std::fs::write(&path, []).unwrap();
        let link = dir.path().join("link");
        symlink(&path, &link).unwrap();
        rejected(&link);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
        rejected(&path);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::hard_link(&path, dir.path().join("alias")).unwrap();
        rejected(&path);
    }
}

#[derive(Default)]
struct StubReclaimState {
    leases: Vec<(&'static str, Option<f64>)>,
    events: Vec<&'static str>,
}

#[derive(Clone, Default)]
struct StubReclaimer {
    state: Arc<std::sync::Mutex<StubReclaimState>>,
}

#[async_trait::async_trait]
impl LeaseReclaimer for StubReclaimer {
    async fn reclaim_if_leader(&self, now: f64) -> Result<ReclaimReport, DataError> {
        let mut state = self.state.lock().unwrap();
        let mut expired_nodes = 0;
        for (status, expires_at) in &mut state.leases {
            if *status == "LEASED" && expires_at.is_some_and(|exp| exp <= now) {
                *status = "OPEN";
                *expires_at = None;
                expired_nodes += 1;
            }
        }
        if expired_nodes > 0 {
            state.events.push("reclaimed");
        }
        Ok(ReclaimReport {
            acquired_lock: true,
            expired_nodes,
            expired_dispatch_guards: 0,
        })
    }
}

#[tokio::test(start_paused = true)]
async fn expired_lease_waits_for_the_configured_sweep_and_is_reclaimed_once() {
    let repo = StubReclaimer::default();
    let telemetry = Arc::new(HostTelemetry::new(Arc::new(RouterTelemetry::new()), None));
    let (shutdown, stop) = watch::channel(false);
    let handle = spawn_reclaimer_loop(
        &BackgroundWriters::default(),
        repo.clone(),
        Duration::from_secs(30),
        telemetry.clone(),
        stop,
    );
    // Let the immediate startup sweep finish before the lease expires.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(telemetry.snapshot().reclaim_leader_runs_total, 1);
    {
        let mut state = repo.state.lock().unwrap();
        state.leases.push(("LEASED", Some(1.0)));
        state.leases.push(("LEASED", Some(now_seconds() + 3600.0)));
    }
    tokio::time::sleep(Duration::from_secs(28)).await;
    assert_eq!(telemetry.snapshot().reclaim_leader_runs_total, 1);
    assert!(repo.state.lock().unwrap().events.is_empty());
    tokio::time::sleep(Duration::from_secs(2)).await;
    {
        let state = repo.state.lock().unwrap();
        assert_eq!(state.leases[0], ("OPEN", None));
        assert_eq!(state.leases[1].0, "LEASED");
        assert_eq!(state.events, ["reclaimed"]);
    }
    assert_eq!(telemetry.snapshot().reclaim_leader_runs_total, 2);
    tokio::time::sleep(Duration::from_secs(30)).await;
    let snapshot = telemetry.snapshot();
    assert_eq!(snapshot.reclaim_leader_runs_total, 3);
    assert_eq!(snapshot.reclaimed_items_total, 1);
    assert_eq!(repo.state.lock().unwrap().events, ["reclaimed"]);
    shutdown.send(true).unwrap();
    handle.await.unwrap();
}
