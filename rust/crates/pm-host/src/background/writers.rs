//! Local, opt-in ownership of background writers during same-machine upgrades.
//! Each writer holds the shared file description until its last await returns.
//! Do not tie the lock to an individual HTTP connection or to a pool checkout.

use std::future::Future;
use std::path::Path;

use tokio::sync::watch;
use tokio::task::JoinHandle;

#[derive(Clone, Default)]
pub(crate) struct BackgroundWriters {
    #[cfg(target_os = "linux")]
    lock: Option<std::sync::Arc<linux::Lock>>,
}

impl BackgroundWriters {
    pub(crate) fn open(path: Option<&Path>) -> Result<Self, String> {
        let Some(path) = path else {
            return Ok(Self::default());
        };
        #[cfg(target_os = "linux")]
        {
            let lock = linux::Lock::open(path)
                .map_err(|e| format!("PROOFMESH_RUST_BACKGROUND_LOCK_FILE: {e}"))?;
            Ok(Self {
                lock: Some(std::sync::Arc::new(lock)),
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = path;
            Err("PROOFMESH_RUST_BACKGROUND_LOCK_FILE requires Linux".into())
        }
    }

    pub(crate) fn spawn(
        &self,
        shutdown: watch::Receiver<bool>,
        run: impl Future<Output = ()> + Send + 'static,
    ) -> JoinHandle<()> {
        #[cfg(target_os = "linux")]
        if let Some(lock) = self.lock.clone() {
            return tokio::spawn(async move {
                let mut stop = shutdown;
                if *stop.borrow() {
                    return;
                }
                tokio::select! {
                    biased;
                    _ = stop.changed() => return,
                    _ = lock.acquire() => {}
                }
                if !*stop.borrow() {
                    run.await;
                }
                // One clone per task, including while a final request drains.
                drop(lock);
            });
        }
        drop(shutdown);
        tokio::spawn(run)
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::fs::{self, File, OpenOptions};
    use std::io::{self, ErrorKind};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use tokio::sync::OnceCell;

    pub(super) struct Lock {
        file: File,
        path: PathBuf,
        acquired: OnceCell<()>,
    }

    impl Lock {
        pub(super) fn open(path: &Path) -> io::Result<Self> {
            // Both units must open the same provisioned, persistent inode.
            // Never create, truncate, unlink or write a PID into the file.
            if !path.is_absolute() || path.canonicalize()? != path {
                return Err(io::Error::other("expected a canonical absolute lock path"));
            }
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(path)?;
            let meta = file.metadata()?;
            if !meta.is_file() || meta.nlink() != 1 || meta.len() != 0 || meta.mode() & 0o022 != 0 {
                return Err(io::Error::other(
                    "expected a dedicated empty regular lock file",
                ));
            }
            let lock = Self {
                file,
                path: path.to_owned(),
                acquired: OnceCell::new(),
            };
            if lock.try_acquire()? {
                lock.acquired.set(()).expect("new lock");
                tracing::info!("background writers acquired local lock");
            } else {
                tracing::info!("background writers waiting for local lock");
            }
            Ok(lock)
        }

        fn try_acquire(&self) -> io::Result<bool> {
            let opened = self.file.metadata()?;
            let current = fs::symlink_metadata(&self.path)?;
            if opened.nlink() != 1 || (opened.dev(), opened.ino()) != (current.dev(), current.ino())
            {
                return Err(io::Error::other("background lock file changed"));
            }
            // SAFETY: the file owns this live descriptor for the entire call.
            if unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return Ok(true);
            }
            let e = io::Error::last_os_error();
            if e.kind() == ErrorKind::WouldBlock {
                Ok(false)
            } else {
                Err(e)
            }
        }

        pub(super) async fn acquire(&self) {
            self.acquired.get_or_init(|| async {
                loop {
                    match self.try_acquire() {
                        Ok(true) => {
                            tracing::info!("background writers acquired local lock");
                            return;
                        }
                        Ok(false) => tokio::time::sleep(Duration::from_millis(100)).await,
                        Err(error) => {
                            tracing::error!(%error, "cannot acquire background writer lock, staying idle");
                            tokio::time::sleep(Duration::from_secs(5)).await;
                        }
                    }
                }
            }).await;
        }
    }
}
