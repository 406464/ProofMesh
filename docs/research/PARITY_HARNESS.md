# Goldbach parity research harness

This is an offline research gate for issue #710. It runs an actual arithmetic
experiment, records the route to a frozen ProofMesh node, and exports entries
for the Host's existing `search_toolkit_catalog` interface. It does not
manufacture a Lean proof or an analytic estimate from finite data.

## Reproduce

Python 3.11+ and the standard library are sufficient. From the repository root:

```sh
python scripts/parity_research.py docs/research/prime_liouville_shift.json --out parity-report.json
```

## v0.2 plugin gate and Researcher batch

Three schema-2 configurations live beside this document:
`reflection_mobius.v02.json`, `bilinear_type2.v02.json`, and
`short_interval_entropy.v02.json`. The offline batch command is:

```sh
python scripts/parity_research.py --batch-dir docs/research --out-dir parity-out --timeout 120
```

To also export a unified Rust-Host-searchable `toolkit_catalog.json` snapshot
across all valid schema-2 candidates in the batch:

```sh
python scripts/parity_research.py --batch-dir docs/research --out-dir parity-out \
  --catalog-out parity-catalog.json --revision <40-hex-sha> \
  --lean-toolchain leanprover/lean4:v4.36.0
```

It reads at most 32 candidate JSON files (at most 1 MB each), with at most
32 even `N` values per probe and sieve limit `<= 10^7`, and
writes one deterministic report per schema-2 probe plus `index.json`. Run it
in a controlled offline workspace; the timeout is checked during probe loops,
and the `N` bound limits sieve size. The command does not execute arbitrary
candidate code or write to ProofMesh proof nodes. A Researcher can add JSON
candidate configurations and use the index to discard `negative_finding`
results. The Rust Host searches exported research catalog entries; it does
not run Python or accept numerical results as Lean imports.

Both controls use the same statistic and are normalized by their own sample
mass. The global control is `1+lambda(k)`. For each `N`, rough controls use
`z=floor(N^delta)` with default `delta=0.15,0.25`, and weight 2 only for
composites with even prime-factor multiplicity and smallest prime factor
greater than `z`. Prime support is logarithmically weighted across all three
probes; in `bilinear_type2`, weights are evaluated on the shifted target
`r = N - m*k >= 3` over the dyadic Type II box `M <= m < 2M`,
`N/(2m) <= k <= (N-3)/m`, giving `O(N)` prime mass instead of empty prime-power
support.

`reflection_mobius` measures signed `lambda(N+shift-k)` correlation and
reports means and across-sample variance by `N mod 6`. The name is an API
label; the implemented sign is Liouville, not Möbius. `bilinear_type2` tests
configurable `alpha(m) beta(k)` against shifted targets `r = N - m*k >= 3` in a
dyadic `m` interval and corresponding `k` range. `short_interval_entropy`
compares empirical mutual information of `lambda(k+1)` and `lambda(k+offset)`
in three short windows. Overlapping windows contribute each integer only once;
reports list the effective intervals. All three probes compute prime, global,
and all rough-control columns in a single pass per `N`. These are finite,
support-conditioned diagnostics. The log-log slope in each report is a fit of
`log(abs(prime-control difference))` against `log(log N)`; it is not an
asymptotic theorem.

The conservative `candidate_positive` triage requires roughness exponents
0.15 and 0.25, three distinct decade bins, and prime and rough support
counts of at least 100 in the final three bins. Same-sign separation must
exceed `5*sqrt(1/prime_count_floor + 1/rough_count)` at each selected bin,
with fitted slope above -0.1.
Every other result is `negative_finding`. This heuristic does not compute a
rigorous variance, confidence interval, or multiple-testing correction, so
even a positive result remains numerical and requires independent analysis.
An intentionally trivial small-prime-factor statistic in the tests separates
from the global control but fails the rough-control gate.

The committed baseline reports at `N <= 10^6` are all negative findings:

| Plugin | Prime statistic at `N=10^6` | Rough `delta=.25` | Verdict |
| --- | ---: | ---: | --- |
| `reflection_mobius` | -0.003215 | 0.003608 | `negative_finding` |
| `bilinear_type2` | 0.001363 | -0.007414 | `negative_finding` |
| `short_interval_entropy` | 0.001498 bits | 0.000413 bits | `negative_finding` |

The corresponding reports and configuration hashes are in the checked-in
`*.v02.report.json` files. Their `target_node` is
`short2_simultaneous_peaks`. To index a single report or an entire batch,
export a pinned catalog as shown above. Research entries expose `probe_type`,
`rough_control_verdict`, and `config_sha256` (including in compacted
`search_toolkit_catalog` results); search results keep
`reuse_mode=research_reference` and are excluded by `only_importable=true`.

The report computes Liouville signs by a smallest-prime-factor sieve. For each
listed even `N`, it compares the signed mean of `lambda(N-p)` weighted by
`log(p)` over odd primes `3 <= p < N` with a control weighted by
`nu_+(p)=1+lambda(p)` over the **same odd range**. Each sum is divided by its
own total mass; `nu_plus_scale_to_prime_mass` records the exact finite mass
matching factor. This avoids claiming separation caused solely by the
control's different density. The candidate JSON bytes are SHA-256 pinned.

The committed report at `N=1000, 10000, 100000, 1000000` yielded prime signed
means `-0.10886, 0.02206, -0.00482, -0.00322` and control means
`0.00862, -0.08357, -0.00939, -0.00323`. The two means nearly coincide at
the largest sample. These values are finite observations, not an
error term. In particular, a single sample separating the means is not
evidence of a uniform parity-breaking theorem; a candidate that agrees with
the control may still be useful when supplied with an independent signed
input.

To make the record searchable by the Rust Host, pass a **pinned** source
revision and the exact Lean toolchain of the target deployment:

```sh
python scripts/parity_research.py docs/research/prime_liouville_shift.json \
  --out parity-report.json --catalog-out parity-catalog.json \
  --revision "$(git rev-parse HEAD)" --lean-toolchain leanprover/lean4:v4.36.0
```

The catalog can be configured as the Host's toolkit snapshot using the
existing `toolkit_catalog_path` setting. Search for `kind=research` and the
node ID. The research entry has `reuse_mode=research_reference` and is
excluded by `only_importable=true`. The second entry records the exact type of
the previously Lean-checked `short2_finite_variance_transfer` node from the
ProofMesh snapshot. It intentionally has no `import` field: the source module
and verifier readiness still have to be indexed in the current task baseline
before direct import. The signature file is a record of that prior check, not
an independent recheck by this script.

## Relation to the Blue Linnik peak leaf

The frozen `short2_simultaneous_peaks` version 1 statement requires, for all
sufficiently large even `N`, a minor-arc integral of
`max(|S_prime|^2-C,0) * max(|H|^4-A,0)` at most `1.9 N |D|^2`. The exact `A`,
`C`, major-arc definition, and quantifiers remain in the node. The signed
shift statistic tested here does **not** imply that integral bound. The report
lists the missing theorem relating them, uniform error control, and a
Lean-checked implication. A separate binary energy estimate around `2.1764`
versus its `2.19` allowance addresses another part of the route; it is not a
substitute for the prime-weighted `1.9` peak bound. Likewise a generic sieve
moment with a larger constant does not close this leaf.

The `Nat.log 2 N / 20` scale means `L >= 2` first occurs near `N=2^40`.
Consequently a direct finite scan of the frozen peak integral at meaningful
`L` is not a practical experiment on ordinary hardware. This harness tests a
cheaper signed diagnostic and says explicitly that the crucial deduction is
absent. Future candidate evaluators can use the same route record fields,
normalization discipline, and catalog proof-status separation.

## Promotion rule

Keep numerical, conditional, Lean-checked reduction, and fully proved states
distinct. Do not promote this record to a ProofMesh proof node until a theorem
supplies the implication to the frozen statement with the exact `1.9` budget
and all assumptions discharged. Run `python tests/test_parity_research.py`
for the deterministic sieve and report checks. Rust catalog behavior is
covered by the `pm-service` unit tests.
