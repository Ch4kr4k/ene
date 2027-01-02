# Ene synthetic strategy data v2 · shadow only

2 January 2027 · Data handoff · Seed 63057

**Use `candidate_v2/data/train.jsonl` for future fitting and validation for selection.** Keep the family test closed until the model and selection procedure are fixed. The supplied trainer still targets v1. No training, live inference, worker dispatch, session collection or change to Ene is part of this release.

## Compatibility and rollback

The dataset version is `ene.synthetic.v2`. The wire contract remains `ene.strategy.v1`. The schema is byte-identical to v1. The frozen Python teacher still supplies the three labels, including FP64 scoring, rounding to six places and first-class tie breaking. Only the 16 numeric features in schema index order may enter inference. Clip to caps and cast to FP32. Unknown quota maps to −1 and zero stays zero. Never feed task IDs, steps, scenarios, teacher outputs, filenames, admission records or later observations to a model. Any future change to semantics, order, null handling or labels needs agreement with the Rust implementer and a new contract before fitting.

To roll back, select the original sibling `data/` and `reference/` under SynthDataGen and run `sha256sum -c SHA256SUMS` from there. The original 14 entries and checksum file remain intact. No installed model or configuration needs reverting.

## Splits

| Split | Independent groups | Rows | Direct | Coordinated | Orchestrated |
|---|---:|---:|---:|---:|---:|
| Train | 2,100 | 8,400 | 4,385 | 3,236 | 779 |
| Validation | 450 | 1,800 | 954 | 687 | 159 |
| Reserved test | 450 | 1,800 | 297 | 1,200 | 303 |
| Separate probes | 8 | 21 | 5 | 7 | 9 |

Each randomly generated task has its own deterministic random stream, one initial plan and three later snapshots. Retries, leases and observations stay inside the task. All 12,000 normalized FP32 inputs are distinct. Ten development families each supply 210 training and 45 validation tasks. Serial migration and integration supply 225 test tasks each. The test underwent generation, counting and integrity checks only. These families were present in v1, so this holdout applies only to future v2 training from scratch. The same frozen teacher and simulation assumptions span all splits. The class mix shifts substantially in the reserved test.

## Simulator audit

V1 samples widths, workers and depth without a concrete graph. Its progress counter estimates remaining work. Repetition can occur even on a first call and token counts can rise after allowance exhaustion. On the 1,800 v1 validation rows, 29 transitions added tokens after zero and 99 snapshots showed active workers with missing or zero quota. The latter is ambiguous without reservation history. No v1 validation row reached 99% context utilization.

V2 derives readiness and longest remaining path from a directed acyclic graph. A unit owns a distinct synthetic work area. Outstanding predecessors block it, a lease removes it from the ready set, cancellation returns it, and stale results cannot finish it. Completion releases dependents. Repeats require an equivalent unsuccessful call in the 16-event window without intervening progress. Progress uses the last eight completions. Edited paths are synthetic unit and file indices. Only their distinct count is exported.

For these fixtures a known balance uses a 360,000-token allowance, up to three child slots and 1,024 reserved tokens per outstanding attempt. Initial tokens precede the opening balance. Unknown quota permits local primary work only. At zero, outstanding local tools can complete without new model tokens. On v2 validation, both counts above fell to zero and 12 rows reached at least 99% context. Active workers appeared in 168 rows versus 523 in v1. These are simulator choices, not production thresholds or measured usage.

## Challenges and exclusions

`data/challenge.jsonl` is independent of random trajectories. Each task ID groups siblings. Step is a variant index here. The two four-file graphs yield direct for the long chain and orchestrated for a wide join. The suite also covers 16 failed builds with no ready units, width 0–3, missing/zero/near-zero allowance, near-full context, a healthy job above several caps, and a late reply after lease cancellation. In the tie group only quota changes. At 0.292753 direct and coordinated both round to 0.559565, so direct wins.

`data/admission.json` contains three in-memory dry runs per probe from isolated copies of the same state. Direct adds no workers, coordinated adds one and orchestrated adds two. Check available work, slots, reservations and an illustrative 1% free-context threshold for new children. Five teacher choices were denied, three on quota and two on context. Direct means no new delegation and grants no spending. No action was executed. Selected actions, verification, latency, extra tokens and retries remain null. These records exercise feasibility only. A future controlled trial needs equivalent models, permissions, context and budget, with verified correctness compared before costs or speed.

`data/invalid.json` contains 13 mutation recipes applied in memory to valid fixtures. These cover absent fields, NaN, negatives, illegal nulls, fractions, booleans, extra metadata, unsupported versions, damaged parameters and disabled shadow protection. They never enter a split. No historical or private data was used.

## Imitation results

| Policy on validation | Agreement | 95% task interval | Macro F1 | Disagreements | False escalations | Probe errors |
|---|---:|---:|---:|---:|---:|---:|
| Frozen rules | 100% | 100–100% | 1.0000 | 0 | 0 | 0/21 |
| Direct only | 53.00% | 49.56–56.50% | 0.2309 | 846 | 0 | 16/21 |
| Frozen v1 shadow | 97.67% | 96.89–98.33% | 0.9751 | 42 | 15 | 1/21 |
| New model | Deferred | — | — | — | — | — |

The rules reproduce their own labels. An escalation is a prediction above the teacher in class order. It does not indicate actual dispatch. The frozen network disagreed on 2.33% of validation rows across 40 tasks. Limited quota accounted for 15 errors, review 7, test expansion, build repair and context pressure 4 each, cross-crate and worker recovery 3 each, documentation 2 and the other two families zero. The sole challenge miss was just above the direct/coordinated tie.

`evidence/metrics.json` contains confusion matrices, errors and per-family results. Percentile intervals resample whole validation tasks 2,000 times with seed 63058. Macro F1 uses three fixed classes with zero for an absent class. Hand-selected probes have no population interval. No success, latency or cost improvement has been measured. The simulator holds the final unit open for four observations, uses approximate context and tool costs, and samples worker behavior independently of the recommendations. It cannot estimate the benefit of choosing a strategy.

## Reproduction

Run from SynthDataGen. Python 3.14.10 and rustc 1.100.1 were used. Python uses only the standard library. The isolated Rust test uses locked serde_json dependencies. Offline Cargo requires a populated cache. Output directories must be fresh. Leave Python assertions enabled.

```bash
set -eu
work=$(mktemp -d)
export CARGO_TARGET_DIR="$work/target"
sha256sum -c SHA256SUMS
sha256sum -c candidate_v2/SHA256SUMS
python3 -B validate.py data
python3 -B check_model.py reference
python3 -B generate.py "$work/v1"
python3 -B validate.py "$work/v1"
diff -qr data "$work/v1"
python3 -B -m candidate_v2.build build "$work/v2"
diff -qr candidate_v2/data "$work/v2"
python3 -B -m candidate_v2.report "$work/report"
diff -qr candidate_v2/evidence "$work/report"
python3 -B -m unittest -v candidate_v2.test_candidate
cargo fmt --manifest-path candidate_v2/parity/Cargo.toml --check
cargo test --manifest-path candidate_v2/parity/Cargo.toml --offline --locked -- --nocapture
cargo clippy --manifest-path candidate_v2/parity/Cargo.toml --offline --locked --tests -- -D warnings
```

The standalone Rust test reads raw JSON through schema indices, independently scores the teacher and computes FP32 inference. It checks all six original cases and 21 new cases in `evidence/golden.json`. The original maxima were 0 on inputs, 3.82e-6 on logits and 1.05e-7 on probabilities (rounded up). Limits were 1e-6, 1e-4 and 1e-5 respectively. All predicted classes matched. The 21 new vectors matched the scalar results exactly on this host. This checks fixture interoperability only. The eventual Ene implementation still needs its own integration test.
