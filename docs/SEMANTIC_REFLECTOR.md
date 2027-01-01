# Guarding new Lean decomposition obligations

Issue [#1475](https://github.com/ProofMesh-org/ProofMesh/issues/1475) spans the
Host and the independent ProofMesh-Verifier executor. This is an opt-in pilot.
Keep `PROOFMESH_GLUE_REFLECTOR_V1` unset during a rolling upgrade.

## Ordering and recovery

1. Install a Verifier with the matching `pmReflectorV1` protocol on **every**
   trusted L1 worker. Test cold and prewarmed workers against a disposable
   project. Older executors cannot compile a marked obligation.
2. Apply the normal Host migrations, including the read-only
   `member_reflector_rejections` view. Drain outstanding inline plans.
3. Enable `PROOFMESH_GLUE_REFLECTOR_V1=1` only on an isolated Host with
   paired workers. The pilot requires an existing full `import Mathlib` in
   the effective imports. A module with an explicit `Lean` path component
   (including `Lean.Meta`) disqualifies the entire header even alongside
   `Mathlib`. The worker's normal token guard rejects such imports before
   probe expansion. Expect an ordinary `COMPILE_ERROR` with no semantic
   rejection recorded. Direct Lean probe tests skip this worker guard.
   Headers with only `Init` or narrow Mathlib imports receive no marker.
   Unmarked glue keeps the ordinary verification and draft auto-close
   paths. The Host does not broaden import permissions. Keep this pilot
   isolated until the production import mix and end-to-end p99 are verified.
4. To back out, stop accepting new decompositions, drain signed requests,
   unset the Host flag and restart the Host before downgrading any worker.
   Existing receipts and the reporting view need no rewrite.

The Host disables optional draft auto-close for marked glue so the trusted
compiler sees each original child. It binds the total dependency count and
the number of pre-existing dependencies to the source digest. The first
binders are de-duplicated prerequisites and shared/retained children. Only new
children are audited. MCP decompositions, structured replans and v4 glue
deliveries share that assembler. No new Lean input from the member runs as a
probe. Leaf and whole-task submissions retain their original paths.

## Results and evidence

The executor retains import, scope, frozen type, version and axiom checks.
It runs the fixed Lean probe in the same invocation, using the existing
process deadline, a shared 50,000-heartbeat budget and cooperative time checks.
An inconclusive result is an infrastructure fault. It is never counted against
the contributor. Only four exact codes from authenticated proof rejections
are included in the report.

| Code | Action |
|---|---|
| `REFLECTOR_EQUIVALENT_TO_PARENT` | Prove the parent or provide a distinct intermediate goal. |
| `REFLECTOR_DUPLICATE_CHILD` | Reuse the existing equivalent statement. |
| `REFLECTOR_TRIVIAL_CHILD` | Inline the elementary step in the glue proof. |
| `REFLECTOR_UNUSED_CHILD` | Remove the unused dependency or supply a genuine derivation. |

The view counts retained jobs and v4 deliveries, not poll attempts. Restrict
access to operators. A flag is a lead for review, never an automatic sanction.

```sql
SELECT member_id, error_code, rejection_count, last_rejected_at
FROM member_reflector_rejections
ORDER BY rejection_count DESC;
```

## Tests

```sh
cargo test --manifest-path rust/Cargo.toml -p pm-service --lib reflector
cargo test --manifest-path rust/Cargo.toml -p pm-data --test pg_reflector_rejections
```

Use an isolated PostgreSQL 16 database for the second command. In the paired
Verifier checkout set `PM_REFLECTOR_LEAN` to an absolute path to Lean 4.36.0.

```sh
cat tools/reflector/SemanticProbe.lean tools/reflector/Regression.lean | "$PM_REFLECTOR_LEAN" -DautoImplicit=false --stdin
cargo test -p pm-executor --lib reflector -- --include-ignored
```

For the full worker check, use a disposable Linux Docker environment and
the matching reflector-capable server and participant image. The ordinary
participant smoke keeps its existing cases unless explicitly requested.

```sh
python scripts/e2e_participant.py --host "$PM_HOST_BIN" \
  --verifier-server "$PM_VERIFIER_BIN" --image "$PARTICIPANT_IMAGE" --check-reflector
```

The extra signed receipt checks cover an unmarked, guard-rejected `Lean`
import, a marked `Mathlib` child equivalent to its parent, and a valid
two-child `Mathlib` split. Use the paired worker image even if the default
release image predates the protocol.

For latency comparisons include source elaboration, the probe and all
verification checks. Timing only the already compiled MetaM function
understates the cost of the bundled source implementation. Before enabling
outside the pilot, compare matched cold and warm runs using real project
imports, error classes and node counts, and separately verify signed worker
receipts through the Host.
