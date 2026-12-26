# Contributing to the engine

This repository holds the `gsa` engine. See [Scope](SCOPE.md) for the
engine and recipe boundaries, and follow the [Code of conduct](CODE_OF_CONDUCT.md)
when participating in the project.

## What an engine change looks like

- **Start from the [engine contract](docs/design/gsa-contract.md).** It defines the
  action-pass grammar (§B), selection (§C), the hidden seams (§D), the decision
  rows and rc contract (§E), outcome vocabularies (§F), exit codes (§G), the
  `format: 2` run record (§H), failure policy (§I), state layout (§J),
  concurrency (§K) and change control (§L). When a document and the contract
  disagree, the contract wins — fix the document, never the contract in
  passing.
- **Keep the seams where they are.** Install decisions are computed once as
  typed rows; the record is computed once and rendered three ways; resolution
  ladders name their rung; an early exit is a typed `Exit` behind one renderer.
  A change that adds a second decision site or a second counter is the change
  to reject in review.
- **Change hygiene.** Make precise, complete, surgical changes. A behavioural
  change to scheduling, install, state, fetch or signals ships with a fixture
  in the same change, and a change that retires a behaviour removes its dead
  code and its config in the same pass. Do not fix unrelated pre-existing
  issues in the same commit.
- **Fixtures are the test suite.** `tests/*.sh` are self-contained bash
  scripts, non-mutating and `$TMPDIR`-scoped, discovered recursively by
  `tests/run-all.sh`; a new fixture needs no runner edit. The run-record
  machine block (`format: 2`) is the assertion surface — assert on the record,
  not on prose. Stubs fail closed; oracle-shaped stubs stay inline in the
  fixture that gives them meaning.
- **Never weaken a verification.** Checksums, signatures, the PGO payload gate
  and the ABI gates are fail-closed by design. A green run that skipped the
  check is not a green run.

## Validation

Run the relevant checks below before submitting. For documentation changes,
check links and anchors and verify command examples against the owning CLI
or implementation. Before submitting an engine behavior change, use the
full local validation block.

```sh
tools/fmt.sh                                 # rustfmt check
cargo clippy --workspace --all-targets        # must be clean
cargo test --workspace                       # the crate suite
bash tests/run-all.sh                        # the whole fixture battery
GSA_RECIPE_CHECKOUT=~/Projects/gsa-recipe \
  bash tests/run-all.sh                      # the real-recipe-tree sections
gsa -Ma                                      # audit lints are report-only; read the report
```

- **The maintainer runs this block locally as the engine gate.** Report which
  checks ran and any deviations, including a `GSA_TEST_GSA_BIN` run or a missing
  recipe checkout.
- **Formatting is gated.** Use `tools/fmt.sh` (`--write` to apply): `cargo fmt`
  shells out to `cargo-fmt`. The script calls `rustfmt` directly so the check
  also works on nightly toolchains where the wrapper fails at startup.
- `tests/run-all.sh` defaults to the installed `/usr/bin/gsa` — the contract's
  smoke-the-shipped-binary rule — and prints the binary and its owning package.
  `GSA_TEST_GSA_BIN=$PWD/target/release/gsa` is the explicit pre-install
  override and is reported as a deviation, never passed off as validated.
- Fixtures that read the real recipe tree take `GSA_RECIPE_CHECKOUT` and SKIP
  loudly when it is unset: the battery must be green both with and without a
  recipe checkout on disk.
- `cargo test --workspace` runs two supervisor timing tests that are load-flaky
  under full parallelism (pre-existing, measured at HEAD).
  `cargo test --workspace -- --test-threads=1` is the deterministic run.
- Never use a real rebuild as a syntax check.

### Measuring, rather than guessing

`tools/perf/` is a measurement tool, never a gate: no fixture reads it and the
validation block above does not change. A change that claims a performance win
owes the numbers, taken with these scripts and recorded with the delta:

```sh
cargo build --profile profiling              # release codegen + DWARF, for `perf`
tools/perf/bench.sh --runs 7 -- gsa -Q       # median + IQR; the IQR is the noise floor
tools/perf/probe.sh -- gsa -Q                # syscalls + which tree they touch
tools/perf/matrix.sh --out /tmp/matrix.md    # the whole workload set, one run
tools/perf/stub-run.sh --packages 32         # scheduler wall time, no compiler
```

- A difference smaller than the reported IQR is **not measured**, not faster.
  Pair the runs (before/after, interleaved) when the host is busy, and quote
  the count that does not move with load — instructions, syscalls, allocations
  — as the primary evidence.
- Every row records engine identity, the recipe-store commit, the pin set and
  the load average; a row without them is not reproducible.
- Prefer `perf`/`heaptrack`/`strace` counts over wall-clock on a shared or
  hybrid-CPU host: `bench.sh` pins to the Zen 5 cores for exactly that reason.

## Committing

Describe what changed, why it changed, and how you validated it. Sign off
the commit with `git commit -s` and your configured Git identity.

```
Signed-off-by: <the committer's configured Git identity>
```

Use the repository's pull request template when submitting changes.

## Trust and privilege

The engine runs privileged, `makepkg` runs as the build user, and the engine
never prompts for privilege (`sudo -n` throughout). `SECURITY.md` is the trust
model; read it before changing anything that touches privilege, the state root
or a filesystem write.

## Documentation

Place operator instructions in the [user guide](docs/README.md) and
engine design and development notes under [`docs/design/`](docs/design/README.md).
Update the guide that teaches a changed command alongside the code. Changes
to the [engine contract](docs/design/gsa-contract.md) are dated amendments
that name the rule they encode. Keep the rule and pitfall index in
[`AGENTS.md`](AGENTS.md) aligned with changes to the operational contract.
