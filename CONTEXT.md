# gentoo-style-arch

`gsa`, the native Rust engine (workspace `crates/`; interface contract in
`docs/gsa-contract.md`) that builds and installs a curated Arch Linux package
set. The set itself — recipes and declarative topology — lives in its own
repository (`ZhangDM-520/gsa-recipe`), which keeps the same glossary for its
readers; the terms below are the data model this engine implements, so they
appear in code, the contract and the run record. Implementation lives in
`docs/architecture.md`, history in the maintainer's private warehouse, rules in
`AGENTS.md`.

## Language

### Build configuration

**Toolchain family**:
Which compiler a recipe's lane is configured for — `gcc` or `clang`. Resolved
per recipe: the run's `--toolchain`, else the record's `toolchain=` tag, else
the PKGBUILD's explicit driver markers, else `gcc`. Two families with no
decision is a refusal, never a guess.
_Avoid_: compiler stack, toolchain (unqualified — that word also means the
recorded build identity)

**Makepkg composite**:
The generated file a lane is handed as `makepkg --config`: built-in universal
body, built-in per-compiler body, the site files, then the engine's own paths
and job flags. It replaces makepkg's own configuration layering.
_Avoid_: makepkg.conf (that is the host file the engine stopped reading), shim
(the retired job-flags-only shape)

**Build identity**:
The per-recipe marker `<family>|<compiler version line>|<composite digest>`
that decides whether a cached build tree may be reused. The digest excludes
the generated packager stamp. A compiler upgrade or a flag edit changes the
identity and requires cleanup before the next build.
_Avoid_: toolchain marker (informal), version stamp

### Topology

**Recipe**:
One package's build definition: a directory under
`packages/<category>/<package-id>/` holding a `PKGBUILD` and its committed
metadata (`.SRCINFO`, local assets, licence material).
_Avoid_: spec, formula

**Topology record**:
The single per-package statement of topology facts: identity, recipe path,
group membership, build-order edges, and coupled-batch tags.
_Avoid_: map entry, dependency record (names for the pre-2026-09-26 four-file split)

**Version-sync opt-in**:
The validated `version-sync=nvchecker` topology tag that selects a recipe's
build-time provider from its `.nvchecker.toml`; the file's presence alone is
not an opt-in.
_Avoid_: tracker presence means auto-sync

**Group**:
A logical scheduling class (git, stable, core, misc, app, build-tools) with
scheduling semantics such as core-runs-alone, the build-tools dispatch band,
and the app multi-select prompt. Deliberately
overlaps physical layout.
_Avoid_: category (that is the directory layout)

**build-tools group**:
The dispatch-priority class: within a run its members are dispatched before
all other ready packages, but the band never overrides build-order edges and
the plan, `gsa -Sl`, run-record and range order stay topological build order.
Membership is always dual `core,build-tools`.
_Avoid_: toolchain dependency (that is a build-order edge; build-tools is
scheduling, not dependency)

**Build-order edge**:
The fact "this package must build after that one". Not a package dependency.
_Avoid_: dependency (pacman dependencies are a different concept)

**Consumer expansion**:
Selecting a package also selects everything that must rebuild after it — its
transitive consumers, reached by reversing build-order edges (if A lists B in
its `edges`, A consumes B). Prerequisites are never expanded: they are assumed
installed and current.
_Avoid_: dependency chain, downstream deps

**Coupled batch**:
A set of packages whose ABIs must move in the same rebuild pass, declared as
membership tags on topology records with `must`/`should` severity.
_Avoid_: ABI group, batch prose

### Interface

**Action family**:
One of the five pacman-shaped verb clusters `gsa` accepts — `-Q` query, `-S`
build+install, `-B` build-only, `-U` install archives, `-M` maintain — each
with its own letter cluster of action and modifier letters.
_Avoid_: subcommand, verb (word verbs are retired)

**`@` target**:
A selection reference naming a group or user set (`@git`); groups and sets
share one `@` namespace, and membership comes from the topology record only.
_Avoid_: group flag, second selection grammar

**Leaf-only mode** (`--leaf`):
A selection modifier that suppresses consumer expansion and builds exactly
the named recipes — the ABI wave included: its `abi-wave` rows still render,
its members join no plan and refuse nothing.
_Avoid_: no-deps mode, dependency pruning ("dependency" is pacman's)

**Consumer expansion**:
A selection grows by its transitive build-order consumers (the reverse
closure), intersected with the installed world: a recipe installed nowhere
links through nothing, so it is neither broken by a change nor built for it
(contract §C.3 amendment 2026-11-20). An explicitly named consumer is always
in scope.
_Avoid_: dependency closure, reverse-dependency sweep

**With-set** (`--with PKG`):
The repo archives an operator admits to a `-S` run's ONE install transaction,
resolved from the repos (cached, else downloaded) and verified link-by-link.
It is transaction membership, not a build: a stock consumer of a moved soname
has no other coverage class, because only its own upgrade clears it
(contract §E.3 amendment 2026-11-20).
_Avoid_: extra packages, add-on installs (it is the same transaction)

**Rebuild set**:
The installed consumers a transaction strands by removing a soname they link
— reported by the pre-transaction hook as `need-rebuild <package> <soname>`
and by the engine's ABI gate as `abi-consumer` rows. Coverage is transaction
membership: a consumer whose own package rides the transaction is not in it.
_Avoid_: broken packages, revdeps

**Pruning strengths**:
The three maintain wipes, weakest first: `-Mc` (the selection's build trees
and archives), `-Mcc` (every built archive in the workspace plus its
VCS-revision sidecar), `-Mccc` (additionally pulled sources; prints its
targets and stops for confirmation).
_Avoid_: clean/cleanup/nuclear (the retired spellings)

### Build run

**Lane**:
An isolated engine child process group that builds one package at a time
(exec'ing the makepkg supervisor) under a shared CPU/memory budget.
_Avoid_: worker, thread

**Run record**:
One engine run's plan and outcome as data: selection, order, budgets,
per-package status, and the continuation. Prose, dashboard, and machine output
are renderings of it.
_Avoid_: summary (that is one rendering)

**Continuation**:
The restated invocation that resumes or re-runs an unfinished build, derived
from the run record and one flag-rule table.
_Avoid_: resume command (one rendering of a continuation)

**Deferral**:
A lane outcome that parks a package (e.g. anchor sums unavailable) without
being a failure: dependents wait, dispatch continues, the run still exits
non-zero.
_Avoid_: failure, skip

**Intensity profile**:
The resource-budget policy (low…max) derived from host CPU threads and free
memory; overridable but never predicted by hand.
_Avoid_: preset, level

**Install plan**:
The decision data for one install transaction: which archives install, which
skip as already-current, which are refused and why. Execution is separate; the
data is emitted as decision rows.
_Avoid_: install policy (that names the rules; the plan is their output)

**Decision row**:
One typed install-decision line, `<pkgbase> <decision> <reason…>`, drawn from
`install`/`skip`/`refuse`/`noop`/`parked`; computed once, then rendered and
executed without re-deciding.
_Avoid_: log line, message, plan prose

**State root**:
The engine-owned state directory — `/var/lib/gsa` by default, overridable via
`--state-dir`/`GSA_STATE_DIR` — holding the binpkg index, run history, logs,
locks, world and sets.
_Avoid_: `.state` (the pre-gsa layout), workspace state

**Build cache**:
The build user's makepkg working state — build trees (`BUILDDIR`), staging
(`PKGDIR`) and finished archives (`PKGDEST`) — under `~/.cache/gsa` by
default (`GSA_BUILD_DIR` overrides). Defined against the recipe directory,
which holds only the recipe and its committed assets.
_Avoid_: recipe-dir output, in-tree builds

### Verification

**PGO gate**:
The recipe-side verification that no profile instrumentation survives into
shipped binaries: one shared implementation, called per recipe before makepkg
strips. Its symbol predicate is only reachable at this seam.
_Avoid_: per-recipe verify copy (the pre-2026-09-26 recurrence engine)

**Payload verification**:
The engine-side, fail-closed check at the install seam that an archive from an
instrumented recipe carries no baked profiling destination. Whole-set,
post-strip, strings-only.
_Avoid_: central gate (ambiguous)

**Audit lint**:
A read-only drift check run via `gsa -Ma` over recipes, topology, or host
state, reported with the offender named. Report-only by contract; gating
happens in fixtures.
_Avoid_: check, linter

**Fetched-only pattern**:
A recipe's own `FETCHED-ONLY` file: source-basename globs that are fetched at
build time and excused from the local-asset checks.
_Avoid_: carve-out, exception

### Fixtures

**Fixture**:
A non-mutating bash test under `tests/` that synthesizes a scratch workspace
under `$TMPDIR` and asserts on exit status, logs, and output.
_Avoid_: test case (fixtures carry specific conventions)

**Stub**:
A fixture-side fake of a host tool (makepkg, sudo, pacman) whose behaviour the
fixture drives through `GSA_FAKE_*` variables.
_Avoid_: mock

**Frozen oracle**:
A committed reference implementation kept under `tests/assets/` (today the
retired fish engine) for differential testing against its rewrite.
_Avoid_: golden file
