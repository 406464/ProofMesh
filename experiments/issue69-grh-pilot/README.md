# Local GRH retrieval pilot for ProofMesh #69

Two independent Codex sessions attempted the same frozen public theorem on separate local ProofMesh boards. One could read the registered import signatures by page. The other could search those same signatures. This is one paired observation on one machine. It measures the two observed trajectories and their costs.

## Observed results

| Measure | Pagination | Search |
|---|---:|---:|
| Retrieval calls | 6 | 9 |
| Signature rows returned, including repeats | 89 | 8 |
| Draft calls | 3 | 3 |
| Accepted final submissions / submitted | 0/1 | 0/1 |
| Lean rejections / sandbox timeouts across drafts and submission | 3 / 1 | 3 / 1 |
| Claim start to final submission response, seconds | 339.04 | 249.59 |
| Wall time inside the four verification requests, seconds | 189.92 | 107.83 |
| Full participant turn, seconds | 353.48 | 263.83 |
| Harness input tokens, including cached input | 920,265 | 746,804 |
| Cached input tokens | 904,832 | 691,584 |
| Harness output tokens | 6,432 | 4,518 |

One pagination query requested a Mathlib module outside the registered extension scope and returned a permission error. Both final submissions reached Lean and left goals unsolved. Each arm also had one draft time out. Across the two submissions and six drafts, all eight attempts failed to produce an accepted result. Neither arm exhausted the query allowance.

Search returned fewer rows and made more calls on this node. The 89.45-second difference in claim-to-submission time includes an 82.09-second difference in time spent on the participants' independently written verification attempts. This pair gives no estimate of a population solve-rate gain or a cluster latency effect. Cached and repeated model input dominate the raw token counters. The lease token field does not impose a provider-level hard limit or measure price.

## Inputs

- ProofMesh commit `fca4a88602e1d09d40b7db5e493efd736246898c`, Lean 4.36.0 `611c117bfaf7b7ae1cfcf246ce6fba31e8f509e9`, Mathlib `fc4f59e577feb1a4956671bc04ac18aaaf8cd842`.
- Public Goldbach commit `bbd5c2092a96ddd0b36931429672063c80b30bd1` contains 90 catalogue entries with `program == "grh"`. Exactly one, `L-goldbach-gm-unsmooth-psi-ap`, has a nonempty catalogue `imports` list. The trial used that published statement and the two modules in its list. The Lean template also imports Mathlib. The selection is specific to that revision and criterion. [Catalogue](https://github.com/CGandGameEngineLearner/goldbach-proofs/blob/bbd5c2092a96ddd0b36931429672063c80b30bd1/research/gaps.json)
- The public snapshot supplies the frozen statement and contributed declarations under Apache-2.0. `public-node.json` extracts the task fields. `index.json` is a generated rendering of public declaration names and types. Attribution belongs to the Goldbach contributors. [Upstream license](https://github.com/CGandGameEngineLearner/goldbach-proofs/blob/bbd5c2092a96ddd0b36931429672063c80b30bd1/LICENSE)
- Four public modules were compiled from that Git revision in a network-isolated bubblewrap process against matching installed dependency caches. The stock ProofMesh exporter produced one declaration for `GmPrimitiveEulerLoss` and 203 for `GmSmoothedExplicitFormula`. Both arms loaded the same 97,137-byte index, SHA-256 `7517e674628f053255f94d4230254a8de7c4cecc5c54d37c6b2b3e3dcd93889d`. A full sequential scan takes 15 pages.

## Protocol

Each arm ran in a fresh Codex thread with model `codex/gpt-6.2-astra` and high reasoning effort, verified from the respective turn metadata. Each received only its arm-specific command and instructions. The participants chose the queries, drafts and submission bodies. The local HTTP adapter passed them to the standard ProofMesh MCP dispatcher under the Prover role. Each board used a separate in-memory SQLite database and a real Lean verifier in a bubblewrap sandbox. Both boards passed template admission before the timed attempts. The frozen target's own module and source were outside the verifier project.

Each participant could start up to 12 retrieval calls, three drafts and one final submission within 420 seconds of its claim. Searches returned at most five rows. A compilation started within the window could finish afterward. L1 used the same 90-second setting, two CPUs, 8 GiB and 64-process limit. Both leases declared the same 20,000-token budget. This is a ProofMesh lease field. The model harness accounts separately for every call, including repeated and cached input. The two sessions ran concurrently on the same host and used warm dependency caches.

`page.jsonl` and `search.jsonl` preserve the MCP request and reply for each dispatched call, its Unix start time, elapsed seconds from the claim, and service duration. They include the submitted Lean text and diagnostics. Retrieval counts include calls that returned an error. `usage.json` gives model metadata and provider-reported token-counter deltas for the experimental turn with the READY preflight excluded.

## Verification

From the root of the evidence branch run `PYTHONPATH=. python3 experiments/issue69-grh-pilot/verify.py`. This checks the frozen statement and imports and replays the logged retrieval queries against the published index. It also reports recorded draft and submission outcomes and elapsed time.

To regenerate the declaration export in a separate working directory, copy `export_index.py` there, point `GOLDBACH_CHECKOUT` and `PROOFMESH_CHECKOUT` at Git checkouts containing the revisions above, and run it with Python 3. The script expects the matching compiled Lake dependency caches in the Goldbach checkout, a physical Lean 4.36.0 toolchain, and Linux bubblewrap. It compiles only the four public source modules needed for this trial. `server.py`, `call.py` and `prompts.json` record the trial adapter and instructions. The verifier project under the evaluator's cache contained a minimal Lake project, the public dependency caches, and the four rebuilt Goldbach modules.
