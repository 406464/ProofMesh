//! pm-queue: PostgreSQL write-path concurrency for verification jobs.
//!
//! This crate is the Rust continuation of the storage-concurrency work in
//! ProofMesh issue #285 (RS-HOST roadmap #312). It ports the claim/lease
//! contracts that were verified on the Python side with PG16 integration
//! tests into a standalone data-layer crate:
//!
//! - [`queue::claim_next`] claims the top-ranked eligible job with
//!   `FOR UPDATE SKIP LOCKED`, so concurrent claimers lock distinct rows
//!   instead of racing on the same candidate (the write-path base that lets
//!   the global schema advisory lock be dropped);
//! - [`queue::renew_lease`] / [`queue::complete`] keep the epoch + worker
//!   fences of the Python store;
//! - [`reclaim::try_reclaim_election`] is the transaction-scoped advisory
//!   lock that makes expired-lease/job housekeeping single-active across
//!   Host instances.
//!
//! The SQL contract mirrors `proofmesh/queue_backend.py` and
//! `proofmesh/db.py` (Python); the Rust integration tests in
//! `tests/queue_contract.rs` pin the same semantics the Python contract
//! tests pin, and serve as the write-path baseline for the #317 parity
//! harness. Connection management and the shared pool stay with pm-data
//! (#314 Phase 1); this crate takes a `&Client` and documents the
//! transaction boundary the caller must provide.

pub mod queue;
pub mod reclaim;

pub use queue::{claim_next, complete, enqueue, renew_lease, QueueError, VerificationJob};
pub use reclaim::{try_reclaim_election, RECLAIM_ADVISORY_KEY};
