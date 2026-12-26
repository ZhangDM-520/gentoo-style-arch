# `gsa` interface contract v2 — clean-slate re-contract

Date: 2026-10-12. Status: normative contract for the native package manager
`gsa` (one shipped Rust binary). This document defines the CLI surface, the
selection vocabulary, the decision/outcome/exit-code contracts, the run-record
machine grammar `format: 2`, the failure policy, the state layout, the process
contract, and the change-control rules.

It is a **clean-slate re-contract** (owner decision): byte-compatibility with
the fish engine is NOT a goal. The 55 bash fixtures, the `rr_*` run-record
parser (`tests/lib/fixture-lib.bash`), and any user scripts are re-contracted
once, against this document. What IS binding is **behavioural equivalence of
scheduling and install semantics** with `build-all.fish` as documented in
`docs/design/architecture.md`, `docs/design/build-guide.md` and `CONTEXT.md`, unless this
document names the change explicitly (the deliberate changes are: cone-stop
default, the action-pass grammar, `format: 2`, the side-car database, and the
hidden-seam set).

Grounding that constrains this contract (cited inline where binding):
`docs/plans/plan-native-pm.md` §3 (component layout), §3.3 (function mapping), §7
(phases), §9 (testing), §10 (non-goals); `docs/plans/plan.md` §2 (fetch-ahead process
model), §3 (advisory failure semantics), §4 (fetch result codec, verdict
vocabulary); `docs/plans/plan-gentoo-qol.md` §1 (shortlist items that become verbs/rows)
and M4; `docs/design/build-guide.md` (current flags, `--install-decide` rows and rc
contract, run-record `format: 1`); `docs/design/architecture.md` (four-module split,
scheduler invariants); `CONTEXT.md` (vocabulary and terms to avoid);
`AGENTS.md` rules 11, 15, 19, 20, 23, 25 (rule numbers, not page dumps);
`docs/adr/0003-run-record.md` (one record, three renderings);
`tests/lib/fixture-lib.bash` (`rr_*` parser, `GSA_FAKE_*` stub knobs); and the
authoritative current flag inventory `gsa --help` (amended 2026-11-09: the
fish entry point it once named is deleted).

*Amendment (2026-11-18, the agent-era doc retirement).* The design records,
ADRs and fixture inventory this document cites — `docs/plans/*`, `docs/adr/*`,
`docs/gsa-fixture-migration.md` — were retired with the rest of that class, and
git history is their archive. Read any `docs/plans/…`, `docs/adr/…` or
`docs/gsa-fixture-migration.md` citation here and in `crates/` and `tests/` as
a reference to the archive copy at that path (`git show <commit>:<path>`); the
headings, section numbers and anchors are unchanged there, so the reference
resolves. Nothing normative moved: where a record was binding, its rule is
restated here or encoded in `AGENTS.md` or a fixture.

---

## A. Purpose, scope, non-goals

### A.1 Purpose

`gsa` is the native build-and-install orchestrator for the curated recipe set
in `ZhangDM-520/gsa-recipe`, and the package-management surface over it. It replaces the
fish builder (`build-all.fish`, `lib/sources.fish`, `lib/audit.fish`) with one
compiled binary that keeps the same architecture: Recipes / Topology / Builder
/ Runtime state (`docs/design/architecture.md`), with `gsa` as the new Builder.

### A.2 Scope (normative)

1. **Language and shape.** One shipped binary `gsa`, written in Rust
   (`docs/plans/plan-native-pm.md` §2). Internal crate layout is an implementation matter;
   the contract is this CLI and the record grammars below.
2. **pacman relationship — HYBRID.** pacman remains the ONLY installed-package
   database of record and the ONLY transaction executor. Phases 0–3 transact
   exclusively through `pacman -U` subprocesses; direct libalpm bindings may
   arrive later **behind the same decision seam** (§E), never in front of it.
   `gsa` owns a **side-car database** (binpkg index, ABI token and subscription
   records, world/sets, run history) keyed by pacman's local database; every
   side-car row must be reconcilable against pacman's local DB, and a row that
   cannot be reconciled is report-only until `gsa -Md` repairs or prunes it.
3. **Recipe format.** PKGBUILD stays the recipe of record AND the build
   payload: `makepkg` executes it. The engine's read path never evaluates
   recipe shell. It reads committed `.SRCINFO` for metadata and scheduling
   facts, with a strict read-only scan fallback for facts `.SRCINFO` does not
   carry; a recipe whose read path cannot be answered from those two sources is
   a usage-level error naming the recipe and the missing fact, never a shell
   evaluation.
4. **CLI shape.** User-facing CLI only. There is NO ownership-hygiene or
   multi-user administration slice in v2 (state ownership rules are enforced by
   the engine per §J, but there is no user-management verb family).
5. **Action pass grammar.** PASCAL-STYLE PACMAN GRAMMAR: uppercase family
   options (`-Q -S -B -U -M`), lowercase sub-options (§B).
6. **Failure default.** Cone-stop is the default everywhere (§I).
7. **State.** The side-car DB lives at FHS `/var/lib/gsa` early (root write
   accepted); a state-dir override stays first-class for fixtures, unprivileged
   runs, and `$TMPDIR` workspaces (§J).

### A.3 Non-goals (normative, carried verbatim in meaning)

1. **No dependency resolver, slot solver, USE flags, profiles, keyword masking,
   or license gating.** The build-order graph is hand-wired topology
   (`CONTEXT.md`: build-order edge, not "dependency"); the ABI subscription
   model of `docs/plans/plan-native-pm.md` §4 is rebuild-set computation over that graph,
   not a solver.
2. **No second installed database of record.** `/usr` and `/var/lib/pacman`
   belong to pacman; a design that can brick `/var/lib/pacman` is wrong on
   arrival (`AGENTS.md` rule 23).
3. **No sandbox claims.** A recipe executes arbitrary shell at build time; the
   trust model is "review before running" (`SECURITY.md`). The narrowed read
   path (A.2.3) is not a sandbox and must never be described as one.
4. **makepkg verification is never reimplemented and never weakened.**
   Checksums and PGP stay exactly where makepkg enforces them. There is no
   `--skipchecksums` and no `--skippgpcheck` anywhere in `gsa`, in any phase,
   including hidden seams (`AGENTS.md` rule 15; `docs/design/build-guide.md`
   "never passed by the builder").
5. **No byte-compatibility promise** to the fish engine's flags, output
   strings, run-record `format: 1`, or fixture argv shapes (owner decision:
   clean slate). Behavioural equivalence of the scheduling/install semantics in
   §C–§K is the promise.
6. **No parallel installation of multiple versions of one name**, no
   redistribution/signing infrastructure, no multi-host builds. Signed index
   manifests are deferred (§J.4).

---

## B. Action-pass grammar

### B.1 Form

```
gsa <FAMILY>[cluster] [long-modifiers] [targets…] [ranges…] [-- <pacman args…>]
```

- Exactly one family per invocation. A bare `gsa` is a usage error (rc 2) that
  prints `gsa --help`; a build never starts without a selection (invariant kept
  from `AGENTS.md` rule 12).
- The cluster is a run of lowercase sub-option **letters**, family-scoped. One
  **action letter** per invocation (or none, meaning the family's default
  action). **Modifier letters** may join the cluster in any order after the
  action letter. Combining a terminal query letter with a build modifier is a
  usage error (rc 2).
- `-- <pacman args…>` trailing arguments are forwarded verbatim to the
  `pacman -U` invocation of an install transaction (today's `-ia --overwrite
  '*'` idiom). They never reach any other family. An argument that would
  REBIND the database the transaction writes — `--dbpath`/`-b`,
  `--root`/`-r`, `--sysroot`, or a forwarded `--config` — is a usage error
  (rc 2) naming the flag: the engine's gates read the database of its own
  `--config` (§B.8 item 2), so a forwarded override would install into a
  database nothing judged (2026-11-11, blind-review security-auditor F4b).
- Word alias: `gsa fetch` is accepted and is exactly `gsa -Sw` (owner decision
  names it). No other word verbs exist; the verb list in `docs/plans/plan-native-pm.md`
  §5.1 is superseded by this grammar.

### B.2 Families

| Family | Name | Default action | Sources read |
| --- | --- | --- | --- |
| `-Q` | query | list installed workspace packages with side-car columns | pacman local DB (read-only), side-car DB, committed `.SRCINFO` + topology |
| `-S` | build + install | build the selection and install each package before its consumers compile | as `-Q`, plus recipe sources |
| `-B` | build-only | build the selection to archives; the engine installs nothing (makepkg's own dependency check still runs through the engine's pacman shim, so a missing house dependency fails the build) | as `-S`, minus install |
| `-U` | install from archives | install named archives/refs from the binpkg index | side-car DB, archives on disk, pacman local DB |
| `-M` | maintain | report/repair engine state and sets | side-car DB, state root, logs, recipes |

### B.3 `-Q` — query (read-only; installed + side-car DB)

| Spelling | Action |
| --- | --- |
| `gsa -Q` | list installed packages, with side-car columns (abi-token, built version, binpkg instances) where a side-car row exists. On a terminal this is a headerless TABLE — one visible width for every row: name (cap 32, middle-ellipsis), version (tail-ellipsis), `abi=` + 8 hex + `…`, `built=`, and a right-aligned `instances` count; a version that differs from `built=` is `Warn`. The columns are the §B.3 fields, not their bytes: the fit ladder drops `instances`, then `built`, then halves the token, then shortens the version, then the name — a name is what a reader copies, so it goes last, and every row is truncated rather than overflowed (one column is always left unused). A captured stdout prints the flat row `name version abi=<full> built=<full> instances=N`, byte-stable (§L.9); `--machine` forces that row, while `--color=always` instead asks for the human rendering (§L.9's one exception) |
| `gsa -Qi <ref…>` | info: pacman fields plus the side-car record (abi-token, subscriptions in/out, retained binpkg instances, VCS baseline), recipe metadata and the topology record — the merged home of the retired `-Si` (2026-10-28, H8) |
| `gsa -Qs <pattern…>` | search installed names/descriptions (pacman `-Qs` semantics) |
| `gsa -Qg [name…]` | groups/sets and their members (all with counts by default) — the home of the retired `-Sg` (2026-10-28, H5/H7) |
| `gsa -Ql <ref…>` | list owned files (pacman `-Ql` semantics) |
| `gsa -Qo <path…>` | file owner (pacman `-Qo` semantics) |
| `gsa -Qp <archive…>` | archive probe: read `.PKGINFO`, match the binpkg index row, report hash/size agreement. Its rc is the verdict — 0 every archive `agrees`, 1 any finding (`mismatch`, `unindexed`, `unreadable`, `not-a-package-archive`; the `--local-db-check health` shape), 2 a bad argv (a missing path is `archive not found`, never `malformed`) |
| `gsa -Qb [ref…]` | binpkg index rows (retained built instances) |
| `gsa -Qa <ref…>` | ABI report: derived token, `abi-rev=` override if any, subscriptions recorded against it |
| `gsa -Qu` | list update candidates for current GSA-owned outputs using stock versions and development source checks |
| `gsa -Qt` | print resolved topology records `id\|path\|groups\|edges\|tags`, one per line — the tooling data channel (today `--topology`; tooling must never parse `config/` directly) |
| `gsa -Qr` | revdep report over the installed-ELF view: unresolved `DT_NEEDED`, preserved-lib survivors, exact-pin leftovers — live (read-only, rc 0) over an on-demand view. *Correction (2026-10-28, F3):* the row previously read "deferred to a later phase" while the verb shipped; the preserved-lib registry is still Phase 4 (§J.1) and nothing writes it, so that report class is structurally empty until the preserve mode of `docs/plans/plan-native-pm.md` §4.4 lands |

*Amendment (2026-12-16, offline queries under §B.3).* The installed list,
search, reverse dependency scan and archive probe require no recipe workspace
or catalog. `-Qb` reads the index directly for all rows or exact retained
recipe IDs, including retired recipes. Other references use §C.1 resolution.
`-Qi` and `-Qa` can use catalog metadata without a local checkout.

*Amendment (2026-11-11, a zero-row answer).* On the HUMAN rendering a
row-listing query states its verdict instead of printing zero bytes: `-Qb`
renders `binpkg empty …` (a target filter that matched nothing says `… match
the selection`, never that the index itself is empty), `-Qu` `stale clean …`,
`-Qr` `revdep clean …`
(selected by the §L.9 ladder, so `--color=always` reaches it through a pipe).
A clean query must never be mistaken for a broken one. The machine channel
and the data channels (`-Qt`, `-Qs`, and `-Qo`'s pacman passthrough) stay
row-only: a zero-row capture is scriptable and never grows a synthetic row.
Pinned by `tests/gsa-query.sh` §h.

*Amendment (2026-11-25, query tables).* On the human rendering, `-Ql`
aligns package names and wraps long paths within their column, `-Qu` aligns recipe and version columns,
and `-Qr` aligns finding kind, subject, and detail. They use the shared
colour and width rules (§L.9). Machine rows keep their existing shape,
including byte-for-byte pacman stdout for `-Ql`. Pacman stderr and exit
status pass through in both renderings.

### B.4 `-S` — build + install

| Spelling | Action |
| --- | --- |
| `gsa -S <targets…> [ranges…]` | build the selection in build order; install each package's archives immediately after its build and **before any consumer builds** (install-before-dependents, `AGENTS.md` rule 11). Install decision is *checked* (§E) |
| `gsa -Sl [targets…] [ranges…]` | list the ordered selection with the indices ranges address (today `-l`; with no selection, the whole set in build order) |
| `gsa -Sw <targets…>` | fetch-only (live; `gsa fetch` is the alias) (`docs/plans/plan.md` §2): fetch and verify sources ahead of builds; no build, no install. Verdict rows are advisory (§D) — except on a `-Sw` run, where they ARE the work and set the rc. Two honest non-`ok` outcomes (added 2026-11-11): `failed local-source-missing` when a `source=()` entry with no transport is absent from the recipe directory (the build cannot start; the plan row says `fetch local-source-missing`), and `ok unverified-sums` when a REMOTE source is pinned `SKIP` (fetched, never verified — warning-class, never a clean `ok`; a detached signature's `SKIP` is excluded, since makepkg gpg-verifies it). **A disk-floor pause is one decision read by three renditions** (R2-juno-6): the same probe that stops the fetch plans `skip disk-floor`, the outcome row is `deferred disk-floor` (never `succeeded` — nothing happened), and the run is a deferral (rc 5) that keeps the package in `remaining:`. A routine skip (`vcs-only`, `not-a-candidate`) stays `succeeded`: there was nothing to fetch, so it must never re-fetch |
| `gsa -Sy [--config PATH]` | refresh the pacman sync databases (§B.4 pacman database refresh amendment) |
| `gsa -Su [targets…] [ranges…]` | rebuild managed update candidates without refreshing pacman |
| `gsa -Syu [targets…] [ranges…]` | upgrade stock packages first, then check managed rebuilds and run the selected scope as for `-S` |

Cluster letters: `f` = force install (today `-fi`: always run `pacman -U`, no
same-version skip); `c` = prune strength 1 first (today `-c`: remove the
selection's `src/`/`pkg/`/`build/` trees and archives before the skip check, so
the run rebuilds). Example: `gsa -Sfc @git --lanes 2` = clean, build and
install the `git` group's selection with two lanes.

A `-S` run performs the version-sync step before building unless `--no-sync` is
given (behaviour kept). A `core` selection needs no special flag: `-S @core`
installs as it builds; `-B @core` is a deliberate build-only choice whose
archives are installed later by `-U`.

*Amendment (2026-12-16, disposable preparation).* Explicit builds prepare
a private copy of each selected recipe. Version and checksum changes are
validated in that copy. An interrupted preparation cannot publish a mixed
PKGBUILD and .SRCINFO into the development workspace.


*Amendment (2026-10-28, H7/H8/H9 — the `-S` family stops carrying queries).*
The table's `gsa -Ss`/`gsa -Si`/`gsa -Sg` rows are retired: query actions do
not belong to the build+install family (H7) — `-Ss` is gone (pattern search
stays `-Qs`/pacman), `-Si` is merged into `gsa -Qi` (H8, §B.3), `-Sg` is
renamed `gsa -Qg` (H5, §B.3). The `-Su` row was wrong vs `pacman -Su`
semantics (H9): it is now the no-sync stale-set update and `-Syu` is the
sync-first form; both are live (the old "Phase 4" note is retired). Pinned by
the `gsa --help` roster tests (`gsa-cli::help`) and the fixture battery.

*Amendment (2026-12-16, snapshot dispatch).* For weekly snapshot recipes,
preparation advances the staged pin to the last commit at or before Monday
00:00 UTC and updates `pkgver` with it. Stable recipe pins remain release
anchors. The recipe update policy selects the provider.

- **Evidence, not a query.** The commit is resolved from the recipe's own
  `SRCDEST/<makepkg name>` bare mirror (`git rev-list -1 --first-parent
  --before=<boundary>` over `refs/remotes/origin/<ref>`, then
  `refs/heads/<ref>`, then bare; the branch is `_snapshot_ref=` when the
  recipe records it). Nothing is fetched at edit time, and no pin is ever
  placed from the network.
- **The operand is the newest MAINLINE commit at or before the boundary.** The
  walk carries `--first-parent`, so a commit the mirror merely merged from a
  sibling history is never a candidate. Without it `rev-list -1 --before`
  answers the newest commit ANYWHERE in the merged topology: measured on the
  live `rust` mirror, 25 of 30 boundaries picked off-mainline and one picked a
  `clippy` commit whose tree has no `compiler/` at all — a pin that is not a
  snapshot of this project (2026-11-15 amendment; `llvm` was identical 8/8).
- **The version is the recipe's own `pkgver()`**, evaluated in `$srcdir` at
  the new commit — makepkg's `run_function_safe pkgver` cwd — never a second
  derivation (a central `git describe` would drift from the recipe's
  definition). EVERY `#commit=`-pinned source is materialized at its own pin,
  not just the primary: `onlyoffice-git` computes its version from a second
  source's checkout. The saver is `gsa-recipe::sync::snapshot_checkouts`.
- **The name is makepkg's `get_filename`**: an explicit `name::` prefix is the
  checkout name VERBATIM, and only a bare URL is basename-truncated at the
  first `.git` (`${filename%%.git*}`). A rule that truncates both turns
  `onlyoffice.github.io` into `onlyoffice`.
- **Two arms, never mixed.** A missing/unsatisfiable mirror (defective
  evidence) is a DEFERRAL — `source-unfetchable`, rc 5, recipe unchanged —
  because one un-fetched mirror must not abort a full preparation pass. A defective
  RECIPE refuses (rc 3). Refusal keywords: `ref-unresolvable`,
  `no-commit-before-boundary`, `mirror-missing`, `mirror-unusable`,
  `pkgver-evaluation-failed`, `pkgver-unsafe` defer/refuse as their arm says;
  `pkgver-function-missing` and `not-a-snapshot` are NO-CHANGES
  (`NoChangeReason::PkgverFunction` and `::NotASnapshot`), so the exempt
  recipes in a 667-package set cannot redden the pass.
- **Skew is measured at the OLD pin.** The recorded `pkgver` is compared with
  what `pkgver()` computes at the pin the recipe RECORDS; a disagreement is
  named loudly on the report and both fields still move together. Comparing
  against the NEW commit instead reports every ordinary version move as skew.
- Forward-only: a boundary commit that is not a descendant of the recorded
  pin is left alone (`NoChangeReason::Current`), so a second preparation pass in one week
  is a no-op and can never rewind a pin.

*Amendment (2026-11-15, `mirror-unusable` + the in-place heal).* Three
tightenings of the arm above, all code truth:

1. **A present-but-unreadable mirror is its own keyword.** `mirror-missing`
   means the directory is not there — missing evidence, fixed by fetching. A
   directory that EXISTS and that git refuses to read as a repository is
   CORRUPT evidence and reports `mirror-unusable`, naming the path and git's
   own words; the pre-2026-11-15 arm reported it as `ref-unresolvable`, which
   sent the operator hunting a bad ref name for a mirror fault. The two are
   one probe apart (`gsa_model::mirror::mirror_state`: `Absent` / `Unusable` /
   `Usable`), shared by the pass, `-Md` (§B.7) and the build side (§B.5) so
   the three cannot drift.
2. **A swept `refs/` is healed in place before the deferral.** A bare mirror
   whose `refs/` directory was removed (an empty-directory sweep — git never
   removes it) answers `not a git repository` to every question while keeping
   every ref in `packed-refs`. The pass recreates that one missing level,
   re-probes, and continues on `Usable` with one log line per repaired
   mirror; the created level is handed to the build user (rule 60). A mirror
   broken any OTHER way still defers as `mirror-unusable`.
3. **Only `refs/` is ever touched**, so the repair cannot move a pin, drop a
   ref or re-fetch a byte. Repair belongs to recipe preparation and `-Md --fix`; the build
   path only reports (§B.5).

The mirror probe is OWNER-AGNOSTIC by construction (`safe.bareRepository=all`
plus `safe.directory=*`, under `GIT_CONFIG_COUNT=0`): the mirrors are
build-user data and the engine runs as root, so git's `dubious ownership`
guard would otherwise refuse every healthy mirror under a bare root shell and
`-Md --fix` would "repair" the whole source cache. Pinned where real sudo
exists: `tests/gsa-privilege.sh` §i.

Pinned by `tests/sync-snapshot.sh` (move + uncommitted + no-rewind; genuine
skew named, coherent recipe not; non-pin untouched; absent mirror defers;
multi-source evaluation and the dotted `get_filename` name).

### B.5 `-B` — build-only

| Spelling | Action |
| --- | --- |
| `gsa -B <targets…> [ranges…]` | build the selection to archives in the build cache (§J.2: `$GSA_BUILD_DIR` > config `build_dir` > `<build-user-home>/.cache/gsa`; the recipe dir is only the pre-W4 legacy scan fallback) — no install, no `pacman` call |
| `gsa -Bl [targets…] [ranges…]` | same listing as `-Sl` (the listing is selection-shaped, not family-shaped) |

Cluster letters: `c` = prune strength 1 first. Long modifiers as in B.6.

*Amendment (2026-10-17, §B.5 archive location).* The row previously said
"archives beside their recipes" — that is the pre-W4 layout, not the code.
Code truth (`gsa-model::config::build_root`): `$GSA_BUILD_DIR` env > config
`build_dir` > the build user's `~/.cache/gsa`, exactly as §J.2 already
states; the recipe dir survives only as the pre-W4 legacy scan fallback in
archive discovery (§J.2). Wording-only correction (§L.2: no `format:` bump);
behaviour is pinned elsewhere, no fixture changes.

*Amendment (2026-11-15, the mirror gate).* A recipe whose `SRCDEST` mirror is
present but unusable fails its OWN lane before `makepkg` is spawned: the lane
result reason is `mirror-unusable <source name> <mirror path>` (`failed 1`, so
nothing compiled and, under `-S`, nothing transacted), the console and the
package log carry git's own words, and the log names the remedy. The probe
reads the recipe's declared git sources through the ONE mirror-name
derivation (`gsa-recipe::sync::build_mirror_paths` — a `name::` prefix
verbatim, a bare URL truncated at the first `.git`), so it can never refuse a
path the recipe does not use. It reads the EVALUATED `source=()` array, the
same way the snapshot pass does: most real recipes build that array from
variables, so a scan-only gate would guard a third of the roster. An ABSENT
mirror is not a fault: that is
makepkg's own first clone. The build path never heals — writing a shared
source cache from a lane would race every other lane reading it; the repair
is handled by recipe preparation and `-Md --fix` (§B.4/§B.7). Pinned by `tests/anchor-defer.sh`.

### B.6 `-U` — install from archives

| Spelling | Action |
| --- | --- |
| `gsa -U <ref…|archive-path…>` | install the named packages' newest index-complete archives (or the named paths) in ONE `pacman -U` transaction; nothing is built |
| `gsa -Ua` | install ALL index-complete archives in the workspace in one transaction (today `-ia`) — the group-install escape hatch: it cannot satisfy install-before-dependents and must never stand in for `-S` on a set whose members depend on each other (`AGENTS.md` rule 11) |
| `gsa -Uf` | force: bypass the same-version already-installed skip (today `-fi` as applied to installs) |

`-U` accepts `--state-dir`, `--build-dir`, `--config`, `--no-register-ignorepkg`,
`--fail-fast` and `--leaf` (amendment 2026-11-18 below); `--build-dir` is flag-only here (an install run asks
nothing) so the archives a `-B --build-dir X` run wrote are found again —
without it the same `-U` answered `empty-list`, which reads as "everything is
current" (added 2026-11-11). `-Ua` runs in force mode inherently (no
same-version skip), matching today's `-ia` pipeline. An empty eligible set is
`noop empty-list` under `-Ua` and a refusal under `-S` (§E). *Open decision (2026-10-28, I2):* an archive with
no index row (the unregistered named-path case) stands down at the §J.4 gate
instead of refusing — see Open decisions, "index-complete vs the §J.4 gate".

*Amendment (2026-11-18, `-U --leaf`).* An install from archives names exact
archives (§B.6's first row), so it accepts `--leaf` with the same meaning the
build verbs give it: the §E.3 wave's `abi-wave` rows render, but no wave member
becomes a candidate and none renders `refuse abi-consumer-uncovered` for a
package the operator did not name. Without `--leaf` the staged swap is
unchanged: a half-covered wave still refuses. The continuation mirrors the flag
in its true form only (§H.2).

### B.7 `-M` — maintain

| Spelling | Action |
| --- | --- |
| `gsa -Ma` | audit report: legacy paths, package drift, stale runtime artifacts, cargo/rustc recipes with no `rust-git` edge, the recipe-contract lints, installed PGO payload report, `recipe-integrity` (an absent declared local source, a REMOTE NON-SIGNATURE source pinned `SKIP`; a detached signature's `SKIP` is makepkg's normal spelling and is never a finding, and a present sum's agreement with upstream is the sync pass's question — the family prints a `scope=` row saying so), `state-integrity` (unusable side-car lines, index rows whose archive is gone or resized) (today `--audit`), and a closing `audit total <N finding(s)>` row counting every finding row. Report-only by contract (§E.4); exit 0, read the report |
| `gsa -Md [--fix]` | doctor: runtime-state reconciliation — log ownership, stale lane/run artifacts, pacman local-DB health report, binpkg index/`sha256+size` consistency, side-car rows with no pacman counterpart, every corrupt side-car row and every unreadable side-car store (the classes `-Q*` refuses over, a corrupt row being forbidable and never applied — R2-vera-3), the `SRCDEST` mirrors that exist but are unusable (`mirror:<path> unusable <git's words>`: a roster VCS source name carrying the bare-repository shape, `HEAD`+`objects/`, that `mirror_state` cannot read — `--fix` restores the swept `refs/` and reports `repaired`/`refs-restored`, one failure never aborting the others, §B.4 amendment 2026-11-15), and the §K.3 RUN lock (`run-lock:<path> <status> …`: absent/free/a live holder are `health ok` statements, a lock no live gsa process holds is a `stale-run-lock` finding carrying the exact `rm` — 2026-11-15 amendment). The run-lock row is the documented home for a lock diagnosis, since `--stale-lock-check` is a hidden seam (§D.1). Default reports; `--fix` applies the named repairs; a corrupt row is NAMED and left to a human (STD-R3-02) |
| `gsa -Mi [--prune\|--backfill]` | IgnorePkg closure repair of the target `pacman.conf`: default reports drift; `--prune` removes stale entries; `--backfill` adds missing ones the workspace actually BUILT (an archive shipped the name; a declared-but-never-built name is skipped with a summary row, because it would pin the STOCK package — today's hidden `--register-ignorepkg`). The report's header counts the CLOSURE it introduces (`entries=N in-use=N stale=N`), names the installed-DB census as a classification input only, and closes with ONE `ignorepkg drift missing=N addable=N unbuilt=N` summary whose `addable` is exactly the set `--backfill` plans (2026-11-15 amendment) |
| `gsa -Ml [--tail <ref>] [--keep N]` | per-package log browse/tail; `--keep N` is the log-retention prune |
| `gsa -Mm` | mirrors: dedupe VCS source clones into canonical mirrors (today `--link-sources`). Confirmation-gated on its DESTROYED SET (§K.3): a `clean` plan applies without asking; a plan that links or rewrites prints its targets and, without `--noconfirm`, stops rc 3 `confirmation-required` (on a TTY it asks one `y`/`N` question first). Must run as the build user, never under a root supervisor (its run lock falls back to the build-user cache root when the state root's lock is unopenable to the build user — §K.3) |
| `gsa -Mc <targets…>` | prune strength 1: `src/`/`pkg/`/`build/` trees and archives of the selection (today `-c` as a wipe) |
| `gsa -Mcc` | prune strength 2: every built archive in the workspace plus its VCS-revision sidecar; symlinks are never deleted or followed (today `-cc`). Confirmation-gated on the DESTROYED SET, exactly like `-Mccc`: a plan with archives to remove prints them and stops rc 3 without `--noconfirm` |
| `gsa -Mccc` | prune strength 3: additionally remove pulled sources — source clones, downloaded tarballs (extension-matched to the root `.gitignore` set), staging dirs. Prints its target list and stops rc 3 `confirmation-required` without `--noconfirm` (today `-ccc`) |
| `gsa -Ms [name…] [--add\|--remove <ref…>]` | named sets: list sets and members; user sets are the kv-store/`config/sets` union (§C.2) — `--add`/`--remove` edit the kv side. Computed sets (`@preserved-rebuild`, `@stale`, `@live-rebuild`) are listed but not editable — **`@preserved-rebuild` is Phase 4** |
| `gsa -Mw [--add\|--remove <ref…>]` | world: the explicitly wanted set. Default lists it; `--add`/`--remove` edit it (remove = deselect) |
| `gsa -Mh [--prune] [--show <run-id>]` | run history: list recorded run records and their continuations; `--show` renders one; `--prune` enforces the bounded retention. Every stored row names the record format it was written in (§H.1) |
| `gsa -M --export-build-history` | export the build user's versioned resource history to stdout, without a workspace or sudo. Takes no operands, never creates a file, and is never mirrored |

The strength idiom `-Mc`/`-Mcc`/`-Mccc` is deliberately pacman's `-Sc`/`-Scc`
cache-prune shape. `-Mcc`, `-Mccc` and `-Mm` are confirmation-gated on their
DESTROYED SET (owner decision 2026-11-11): a plan that removes or rewrites
nothing applies without asking; a plan that does asks first — `--noconfirm`
consents, a TTY gets one `y`/`N` question, and every non-interactive caller
(`--machine`, `CI`, a pipe) is refused at rc 3 `confirmation-required` with
the exact paste-safe command. `--dry-run` renders the same targets at rc 0.
`-Mc` keeps its selection-scoped meaning and asks nothing. `-Mh --show` is a
pure read — no confirmation, no gate.

*Amendment (2026-11-11, the destroyed set).* The gate reads the PLAN, not the
cluster's strength: `-Mcc` deletes archives exactly as `-Mccc` deletes
sources, so both stop without `--noconfirm`, while a plan that removes
nothing applies silently (a healthy `-Mm` used to fail on exactly the trees a
script runs it on). On a terminal the gate asks ONE `y`/`N` question on the
error stream (`prompt::interactive_consent` — stdin, stderr AND stdout
terminals, no `CI`, not `--machine`; anything but `y`/`yes` is NO, including
EOF). The plan is what is being consented to, so a CAPTURED plan is not a
consentable one: `gsa -Mcc | tee log` refuses at rc 3 with the paste-safe
command instead of blocking on a question whose subject went into a file. A
non-interactive caller is never prompted and gets the refusal plus the
paste-safe replay (`gsa -Mcc --noconfirm …`). Pinned by
`tests/gsa-maint-v2.sh` §h (PTY consent and decline) and §e (mirrors).
Where this amendment and the 2026-10-17 one below disagree, this one wins.

*Amendment (2026-10-17, §B.7 confirmation semantics).* The `-Mm` row
("Interactive confirmation"), the `-Mccc` row ("asks first"), and the trailing
line (`-Mm`, `-Mccc` and `-Mh --show` "accept a confirmation or a `--dry-run`
rendering") all contradicted §K.3 and the code. Code truth
(`gsa-cli::maint` MaintVerb::Mirrors / strength-≥3 Maintenance gates;
`gsa-maint` `CONFIRMATION_REQUIRED` + `RC_REFUSAL` = 3): the engine never
prompts (a TTY changes nothing) — without `--noconfirm` the verb prints its
plan/targets and stops rc 3 `confirmation-required`; `--dry-run` renders at
rc 0; `--noconfirm` applies. The gate covers `-Mm`/`-Mccc` only: `-Mh --show`
is a pure read with no confirmation at all. Wording-only (§L.2); pinned by
`tests/gsa-maint-v2.sh`, no fixture changes.

*Amendment (2026-11-15, one closure in one number set).* `-Mi` reported three
unrelated numbers for one closure: a header counting the installed-DB census
(`ignorepkg closure installed-db 378 package(s)`), a `missing` row per wanted
name, and a `--backfill` header naming its own planned adds — so an operator
could not tell whether the drift was 2 entries or 941, and nothing on screen
said which names the repair would actually touch. The report now derives
every count from ONE partition (`WantedSplit`: present / addable / unbuilt)
shared with `--backfill`, prints a header that counts the closure it
introduces (`entries=N in-use=N stale=N; <census> consulted for
classification`), and closes the missing rows with ONE
`ignorepkg drift missing=N addable=N unbuilt=N` row. `missing` equals the
`missing` row count and, by construction, `addable + unbuilt`; `--backfill
--dry-run` plans exactly `addable` adds, and the never-built tally equals
`unbuilt`. `--prune` prints the same header (its stale count is its removal
plan). No rc, vocabulary or record change — the rows keep their §F classes.
Pinned by `tests/gsa-maint-v2.sh` §c, falsified RED three ways (header
reverted to the census, drift row dropped, backfill adding the unbuilt names).

### B.8 Global long modifiers (combinable with the families that can act)

| Modifier | Meaning |
| --- | --- |
| `--dry-run` | render the plan without building, installing, fetching, or mutating anything (today `-n`); an install run (`-U`, `-S`) also renders its §E decision rows, while a build plan carries plan rows only — the archives do not exist yet, so there is no install decision to compute |
| `--leaf` | leaf-only selection: build exactly the named recipes, no consumer expansion (today `--no-deps`); the §E.3 ABI wave is diagnostic under it (amendment 2026-11-18) |
| `--skip` | skip-if-fresh resume (today `-s`): skip a package whose archive set is fresh against its recorded VCS baselines; the recipe gate is CONTENT based (the archive's `.BUILDINFO` `pkgbuild_sha256sum` vs the current PKGBUILD's hash, mtime only as the no-record fallback — amendment 2026-11-11 below); the `freshness-waived` and `abi-provider-waived` waiver reasons and the `upstream-unverified` deferral are kept verbatim (`docs/design/build-guide.md` "Skip and resume") |
| `--skip-built` | skip anything already built: newest complete, payload-valid output set at any version; no upstream probes, no waivers; a recipe commit newer than the set rebuilds (kept verbatim) |
| `--vcs-skip-tolerance N` | the `--skip` waive threshold (positive integers only; overrides `GSA_VCS_SKIP_TOLERANCE`) |
| `--no-sync` | build the committed version and sums as-is: no provider query, no anchoring, no rewrite (kept) |
| `--allow-broken-rustc` | skip the rustc sanity probe; escape hatch for runs that compile no Rust (kept) |
| `--no-register-ignorepkg` | skip the dynamic IgnorePkg registration an install run performs at archive acceptance; the skip is loud (kept) |
| `--fail-fast` | restore the stop-dispatch-and-drain failure policy (§I) |
| `--lanes N\|auto`, `--jobs N\|auto`, `--intensity LEVEL` | parallelism overrides (kept; a flag beats its env twin; an explicit `--jobs` above the automatic per-lane ceiling is clamped to it, and an explicit `--lanes` above the package count is clamped to one lane per package — both clamps are announced with the value used — `docs/design/portability.md`) |
| `--state-dir PATH` | state-root override (§J.3); flag beats `GSA_STATE_DIR`. Accepted by every dispatched spelling, inert where the verb never opens the state root — the env twin is honoured process-wide, so refusing the flag made one input spellable two ways (rule 73) and broke a uniform per-job flag set on `-Qg`/`-Qs`/`-Ql`/`-Qu`/`-Qt`/`-Sl`/`-Bl` |
| `--toolchain gcc\|clang` | the run's compiler family, selecting which engine-owned makepkg body every lane is given (§B.11); beats a recipe's `toolchain=` tag, which beats the PKGBUILD inference |
| `--build-dir PATH` | build-cache override (§J.2): `BUILDDIR`/`PKGDIR`/`PKGDEST` land below it; flag beats `GSA_BUILD_DIR` beats config `build_dir` beats the build user's `~/.cache/gsa`. Mirrored into the continuation. Real on build-shaped runs only |
| `--no-build-dir-prompt` | restore the pre-prompt behaviour: resolve the build root silently from the layers above instead of asking on a TTY. Mirrored into the continuation |
| `--no-prefetch`, `--prefetch-ahead N` | advisory fetch-ahead window (default-on): `--no-prefetch` opts out, `--prefetch-ahead N` sizes it; the two are mutually exclusive (added 2026-10-14, see amendment 4) |
| `--config PATH`, `--noconfirm` | pacman-familiar globals; `--noconfirm` consents to the engine's own destroyed-set confirmations (`-Mcc`, `-Mccc`, `-Mm`) and never to a pacman question flag |
| `--with PKG` | (`-S` only, added 2026-11-20) a repo package that joins the SAME install transaction — the only coverage an installed out-of-tree consumer of a moved soname can have (§E.3 amendment). Repeatable; `--with=a,b` is the same set. The name resolves to its current repo archive — `pacman -Si` for version/arch, `pacman-conf [--config PATH] CacheDir` for the cache, `pacman -Sw` on a miss, and an exact `<name>-<version>-<arch>.pkg.tar.*` match (never a `.sig` sibling or a `.part` residue). The archive's own links and pins are verified before it may cover anything, it joins the step whose ABI gate needs it, and the resolved set is mirrored into the continuation |
| `--quiet`, `--verbose` | **deferred**: recognised and refused (rc 2, naming the flag) by every command; never mirrored (§H.2) |
| `--machine` | select the machine vocabulary explicitly (the default when stdout is captured); presentation only, never mirrored (§H.2) |
| `--color auto\|always\|never` | colour for the HUMAN rendering, every family (added 2026-11-11): `auto` (the default) colours only when stdout is a terminal, `TERM` is set and not `dumb`, and `NO_COLOR` is unset or empty; `always` asks for the human rendering WITH colour even through a pipe (the only rendering that has colour), and `never` keeps the terminal's own vocabulary without colour. `--machine` is the machine vocabulary and is never coloured, whatever the flag says — an escape byte in the record, the kv lines or a decision row is a contract break, not a style choice. Colour is never the only signal: every state keeps its word and glyph (`✓ DONE`, `✗ FAILED`, `parked`, `deferred`), so a piped or `NO_COLOR` reader loses nothing. Presentation only, never mirrored (§H.2); resolved once in `gsa-cli::style`, never at a call site |

*Amendment (2026-11-14, per-verb acceptance and the refusal it names).*
"Combinable with the families that can act" is per verb, not a blanket roster.
`-Sw` takes exactly `--state-dir` and `--toolchain`: the fetch spawn is handed
the engine-owned makepkg composite (§B.11), the family CHOOSES which composite,
and `--verifysource` reads the composite's source-cache half — so a fetch that
ignored the family could fetch under a different configuration than the build
that follows it. Every other build-run modifier (`--lanes`/`--jobs`/
`--intensity`/`--build-dir`/`--no-build-dir-prompt`/`--skip`/…) remains a usage
error on `-Sw`, because a fetch dispatches no lane and installs nothing.

The refusal must never contradict itself. It previously printed one fixed
sentence naming the whole build-run roster — including the flag it was
refusing (`-Sw --toolchain` answered "deferred to a later phase: --toolchain
(a later phase owns it; a build run accepts … --toolchain)"). It now derives
its parenthetical from the verb's own accepted set (`this verb takes: …`), the
same vector the gate tests, so the message cannot claim a flag the verb does
not take. Pinned by `tests/gsa-fetch-v2.sh` §i (the clang/gcc composite the
stub is actually handed, plus both halves of the message).

*Amendment (2026-11-08, the build-dir prompt).* A build-shaped run — `-S`,
`-B`, the `-Su`/`-Syu` stale-set build and their `--dry-run` plans — asks
which root the build cache lives under BEFORE anything resolves the layout,
and blocks for the answer on a TTY. The question is skipped when something
already answered it: `--build-dir`, `GSA_BUILD_DIR` (an explicit environment
override is an answer, not a default — it is also what keeps fixtures and
scripts silent), `--no-build-dir-prompt`, or a non-interactive run — a
non-TTY stdin OR stderr (the question is written to stderr, so a redirected
stderr makes it invisible), `CI` set to a non-empty value other than
`0`/`false`, or `--machine`. A runner that allocates a pty (`docker -t`,
`ssh -t`, GitLab's `script`) sets `CI`; before that gate existed the prompt
blocked forever on a question nothing could answer (blind-review 2026-11-11). The prompt
shows the resolved root WITH its provenance (`gsa.conf build_dir`,
`GSA_BUILD_DIR`, `the built-in default`), so a stale config path or a stray
environment override is visible before it is accepted; Enter keeps it, an
absolute or `~/…` path replaces it for that run, `q`/EOF aborts (rc 3,
`prompt-declined`). The
answer is pinned in the process configuration, passed as `GSA_BUILD_DIR` in
the lane and fetch child commands, and mirrored as `--build-dir PATH` in the
continuation. A relative path or an existing non-directory produces a usage
error naming `--build-dir`. Both spellings are refused by non-build families through the
ordinary deferred vocabulary. Pinned by `tests/build-dir-prompt.sh`.

*Amendment (2026-12-15, continuation environment inputs).* Replay uses
`GSA_RECIPE_CATALOG_SHA256` to select the cached catalog and
`GSA_OFFICIAL_RECIPE_PINS` to verify official package base revisions.

Engine environment inputs (the roster `gsa --help` must print; rendered from
`crates/gsa-cli/src/help.rs`, the single layout source): `GSA_CONF`,
`GSA_CONF_DIR`, `GSA_STATE_DIR`, `GSA_BUILD_DIR`,
`GSA_RECIPE_CHECKOUT`, `GSA_LANES`, `GSA_JOBS`, `GSA_INTENSITY`,
`GSA_CPU_THREADS`, `GSA_MEMORY_GIB`, `GSA_BUILD_HISTORY`, `GSA_TARGET_CPU`,
`GSA_RECIPE_CATALOG_SHA256`, `GSA_OFFICIAL_RECIPE_PINS`,
`GSA_VCS_SKIP_TOLERANCE`, and `NO_COLOR` (the standard colour opt-out; the
`--color` flag beats it, and the machine channel is never coloured, §L.9).
`TERM` is read the way every terminal program reads it (colour only when it
is set and not `dumb`) and is not an engine input; `SRCDEST` is NOT an input since the config rework
(§B.11 amendment): the engine owns the source cache through the `srcdest`
key. `GSA_BUILD_JOBS` is engine OUTPUT
exported per lane, never an input. `GSA_FAKE_*` is not an engine vocabulary
(§D.2). `GSA_RECIPE_CHECKOUT` is the recipe repository checkout the real-tree
checks read (the battery's real-tree fixture sections and the `recipe-tree`
integration test): one environment read
(`gsa_model::config::recipe_checkout`), no config rung and no built-in
default, `~`/`~/…` expanded against the build user's home — an engine-only
checkout has no recipe tree, so those checks SKIP loudly (rc 0) rather than
fail.

*Amendment (2026-11-11, the `--skip` recipe gate is CONTENT based).* The
`--skip` row no longer keys "the recipe did not change" to an mtime compare.
The archive records the PKGBUILD hash makepkg built from (`.BUILDINFO`'s
`pkgbuild_sha256sum`, read through `gsa_recipe::pkginfo::buildinfo_field`),
and that record is the gate: a differing hash rebuilds with the named
`recipe-changed` diagnostic regardless of mtimes (a restored or copied recipe
carries an old mtime while its content moved), and a matching hash skips even
when the PKGBUILD's mtime is newer (a checkout or automated `touch` is not a
content change). An archive WITHOUT the record — older makepkg, an imported
archive — falls back to the mtime predicate (`PKGBUILD` newer than the
archive ⇒ `recipe-newer`), the only case the old gate still covers. Both
diagnostics are log detail, not row reasons (§H.3 keeps the row reason `ok`
for a build). The VCS baseline gate is unchanged and follows the recipe gate.
Pinned by `tests/skip-content-hash.sh`; the crate seam is
`freshness.rs::decide()` plus `freshness::pkgbuild_content_hash`.

*Amendments (2026-10-14, cutover gaps G6/G11 + G4).* Three operational
points this section was silent on, resolved as the code behaves:

1. **Workspace discovery (G11):** `gsa` locates the workspace from the
   current directory upward, stopping at the directory holding
   `config/recipe-store.toml` (§B.11). A central-only `config/topology.conf`
   is a diagnostic boundary. The frozen fish oracle under `tests/assets/` is the
   one exception: it resolves its workspace from its own location (historical
   engine behaviour, `build-all.fish` `SCRIPT_DIR`) — which is why a fixture
   runs it from a copy beside the workspace it exercises.
2. **IgnorePkg registration target (G6):** `--config PATH` names the ONE
   `pacman.conf` an install run reads and rewrites (`[options]` `IgnorePkg`
   closure; default `/etc/pacman.conf`); `--no-register-ignorepkg` skips the
   write, and hidden `--install-register <conf> <subject> <names…>` (§D.1)
   names its conf explicitly because it is the isolated write seam.
   The same configuration names the DATABASE every gate reads: its `DBPath`
   (resolved through `pacman-conf DBPath --config PATH`) is the root the
   ABI/NEEDED/checked-skip/registration gates load and the root whose
   `db.lck` the executor probes — never the host's. A named configuration
   whose `DBPath` cannot be resolved refuses (rc 3, pacman-free) instead of
   planning against the host database (2026-11-11, blind-review
   security-auditor F4). `-Mi --config` follows the same rule for its
   installed-DB census.
3. **`--leaf` (G4):** the bare boolean of this table is the only spelling.
   Continuations mirror it only in its true form (§H.2); `--leaf=no` and
   `--leaf=yes` are not accepted spellings and no engine output may contain
   them. *Enforcement landed (2026-10-28, T4):* any `--leaf=<value>` spelling
   is a usage error (rc 2) naming the flag (`gsa-cli::args`), fixture-pinned.
4. **Fetch-ahead modifiers (cutover re-point finding, 2026-10-14):** the
   table above had omitted `--no-prefetch`/`--prefetch-ahead N` although the
   code ships them (`gsa-cli::build::resolve_prefetch`; `--help` roster) and
   §H.2's flag-rule table already mirrored them. Code truth is the decided
   truth here: the table row is the definition, the mirroring rule stays
   §H.2's (non-default values only), and the advisory run log is
   `$STATE/prefetch.log` with the `prefetch-warnings` extension scalar (§H.2
   permits extension scalars without a format bump).

*Amendment (2026-11-30, recipe-local topology).* A workspace marker at `config/recipe-store.toml`
with `version = 1` selects recipe-local topology. The engine discovers
`gsa.toml` under `packages/<id>`. Each manifest requires `id` and
`groups` and may supply `tags`, `provides`, `depends`, `external` and a
`[provider_overrides]` table. Set `checks = true` for a recipe whose
build enables makepkg checks. Paths come from discovery. IDs, groups and tags
follow the existing topology policy. A malformed or unreadable marker or
manifest is a workspace error. A central-only workspace is rejected (§B.11).

The resolver reads committed `.SRCINFO` and applies generic and x86_64
dependency and capability fields by output. It considers runtime and build
requirements, plus manifest additions. Check dependencies create edges when
the manifest opts in. The default follows the engine's `BUILDENV=… !check`
policy. Optional dependencies do not create edges. For each requirement it uses a satisfying override, a
satisfying exact output name, or a unique satisfying virtual provider, in
that order. Version constraints use pacman `vercmp`. Requirements without
local candidates stay with makepkg and pacman. Listing a capability in
`external` delegates that requirement even when the store has candidates.
An unresolved override, ambiguous provider, unsatisfied local version or
cycle refuses the load. Same-recipe requirements create no edge. Resolved
edges feed the existing graph, selection order and ABI batch calculation.
The resolver does not source recipes, inspect installed packages or read
cached archives.


*Amendment (2026-10-17, `--quiet`/`--verbose` disposition).* The table
previously listed `--quiet`/`--verbose` among live "pacman-familiar globals"
alongside `--config`/`--noconfirm`. Code truth is parse-and-refuse: both are
recognised into `deferred_flags` (`gsa-cli::args`) and every command answers
rc 2 `gsa: deferred to a later phase: <flag> …` (`gsa-cli::classify` plus the
rc-usage print) — they appear in no accepted roster (`build::REAL_BUILD_FLAGS`
/ `REAL_INSTALL_FLAGS`, `install::REAL_UPGRADE_FLAGS`, `maint::accepted_flags`)
and are never mirrored (§H.2). `--help` already said exactly this ("Deferred
(parse and refuse, so the message names them)"); the row is split to match.
Wording-only (§L.2); the flag pin lives in `gsa-cli`'s
`deferred_spellings_refuse_with_a_clear_message`.

*Amendment (2026-10-17, "newest" = version-ranked).* Archive and set
selection rank by **version first** (`vercmp` order over the canonical
`epoch:pkgver-pkgrel`), newest-mtime as tiebreak, and keep mtime order when
`vercmp` is unavailable — never lexical order. This defines what `-U`'s
"newest index-complete archives" (§B.6) and `--skip-built`'s "newest complete
set" mean: the highest-version set, set-scoped so the split outputs of one
version stay together. `--skip` set membership is unchanged (it was already
version-keyed). Build **registration** (§J.4) is not selection: a finished
build registers the outputs it just wrote (newest-mtime rank), never the
version-ranked winner — a stale higher-version archive lying beside the
recipe must not become that build's row.

*Amendment (2026-10-28, H2 — output mode is presentation, not vocabulary).*
The human prose surface is the default; the mode follows the terminal (a
captured stdout is a machine) and `--machine` selects the machine vocabulary
explicitly. `--human` is **retired** (2026-10-28): it is no longer a spelling
(§L.1 — a flag absent from `--help` does not exist) and parses as any unknown
flag. `--machine` never mirrors (§H.2): a resume picks its own presentation.
The dumb-TTY rule is §L.9.

### B.9 Capability disposition — every current spelling

| Today (`build-all.fish`) | v2 spelling | Disposition |
| --- | --- | --- |
| `-g/--group GRP` | `@name` targets (`gsa -S @git`, `gsa -B @core`) | renamed: groups and sets share one `@` namespace (§C.2) |
| `-l/--list` | `-Sl` (also `-Bl`) | carried, family-scoped |
| `-n/--dry-run` | `--dry-run` | carried as long-only |
| `-i/--install` | implicit in `-S` | dropped as a flag: the family IS the install decision |
| `-fi/--forceinstall` | `-Sf` / `-Uf` | carried as cluster letter |
| `-ia/--installall` (+ `--overwrite` passthrough) | `-Ua -- <pacman args…>` | carried; pacman passthrough via `--` |
| `--no-deps` | `--leaf` | renamed (leaf-only mode) |
| `-c/--clean` | `-Mc`, and cluster letter `c` on `-S`/`-B` | split: prune verb vs build-run modifier |
| `-cc/--cleanup` | `-Mcc` | carried |
| `-ccc/--nuclear` | `-Mccc` | carried (prints its targets and stops rc 3 `confirmation-required` without `--noconfirm` — §B.7) |
| `-s/--skip` | `--skip` | carried as long-only; short `-s` dropped (collides with the pacman search idiom `-Ss`) |
| `--skip-built` | `--skip-built` | carried |
| `--vcs-skip-tolerance N` | same | carried |
| `--no-sync` | same | carried |
| `--audit` | `-Ma` | carried; still report-only |
| `--audit-lint <family>` | hidden `--qa-check <name>` | renamed (§D.1) |
| `--topology` | `-Qt` | carried as a query action |
| `/etc/gsa.conf` (config layer) | `/etc/gsa/gsa.conf` | moved 2026-11-10 (§B.11): the old file is read as the lowest rung with one warning while the new one is absent, and ignored loudly once it exists |
| `-ln/--link-sources` | `-Mm` | carried |
| `--no-register-ignorepkg` | same | carried |
| `--register-ignorepkg` (hidden one-shot backfill) | `gsa -Mi --backfill` | public maintain verb |
| `--lanes/--jobs/--intensity` | same | carried |
| `--allow-broken-rustc` | same | carried |
| `-h/--help` | `gsa --help` | carried; the roster printed is authoritative |
| package refs: recipe ID / recipe path / case-variant ID / pacman pkgname incl. split outputs / `<id>-snapshot` alias / typo + nearest candidates | same targets | carried verbatim (§C.1) |
| index ranges `22..38`, `22..`, `..15` | same | carried verbatim (§C.3) |
| `app` multi-select prompt, `app-cluster` rows | same behaviour | carried (§C.4) |
| core auto-install; core-runs-solo; `build-tools` dispatch band | scheduler invariants | carried (§K.2); core auto-install is subsumed by `-S` |
| `-s` waiver reasons, deferral reasons (rc 99) | same reason keys | carried (§F, §H) |
| signal/interrupt behaviour (exit 130, full record) | no flag | carried (§I.4, §K.3) |
| run-record `format: 1` | `format: 2` | **re-contracted** (§H) |
| `rr_*` fixture parser, 55 fixtures' argv shapes | v2 fixture parser + re-contracted fixtures | re-contracted once (§D.2, §L) |
| `--install-decide` | hidden `--install-decide` (same shape) | carried as hidden seam (§D.1) |
| `-si/--sepinstall`, any pre-2026-09-17 spelling | — | not carried (already retired) |

Deliberately NOT carried over, with reasons:

- `-s` as a short spelling — the pacman grammar owns short letters per family;
  `s` is search.
- `-i`/`--install` — install-before-dependents is the `-S` family's semantics,
  not an optional flag (rule 11 is satisfied by construction).
- `-g` — replaced by the `@` set namespace; a second group-selection grammar is
  exactly the drift class `CONTEXT.md` warns about.
- Byte-identical output strings, the `format: 1` block, and the old
  `--install-decide` row framing — clean-slate re-contract (§E, §H).
- The verb surface proposed in `docs/plans/plan-native-pm.md` §5.1 (`gsa sync`,
  `gsa build`, `gsa install`, …) — superseded by this action-pass grammar,
  except the single owner-named alias `gsa fetch` ≡ `-Sw`.

---

### B.10 Privilege (the transparent handle)

gsa is pacman-shaped: **reads run as any user; mutations require root.**

| Class | Spellings | Rule |
| --- | --- | --- |
| read-only | every `-Q*`, `-Sl`, `-Bl`, `--dry-run` plans, `-Ma`, report forms of `-Md/-Mi/-Ml/-Mh/-Ms/-Mw`, the hidden read seams (`--install-decide`, `--local-db-check`, `--qa-check`, `--stale-lock-check`, `--complete`, `--print-completion`), `--help` | any user; never writes state |
| mutating | `-S`, `-B`, `-U`, `-Sw`, `-Sy`, `-Su`, `-Mi --prune/--backfill`, `-Md --fix`, `-Ml --keep`, `-Mh --prune`, `-Ms/-Mw --add/--remove`, every `-Mc/-Mcc/-Mccc`, hidden write seams (`--install-register`, `--register-ignorepkg`) | **root required**; unprivileged → early refusal, **rc 3** (§G.1), wording `you cannot perform this operation unless you are root` plus a `sudo` remedy |
| build-user-only | `-Mm` (mirrors) | never under a root supervisor (`gsa-recipe docs/source-sharing.md`); refused with rc 3 when euid 0 |

Under root (`sudo gsa …`):

- every build-side command (the makepkg family, recipe-code evals) is dropped
  to the **build user** (`SUDO_UID`/`SUDO_GID`) via `setpriv`, so `makepkg`
  never runs as root and recipe code never executes as root; the environment
  survives the drop (`GSA_BUILD_JOBS`, `MAKEFLAGS`, `SRCDEST`, fixture stubs);
- a bare root shell (no `SUDO_UID`) is refused for build-touching verbs with
  guidance to `sudo` from the build user — the engine never improvises a user;
- engine-side writes into build-user paths (recipe-tree publishes) are chowned
  back to the build user — the workspace is never left root-owned.

The privilege gate is quiet on success. Refusals explain how to retry.

The gate runs **after each entry's usage preflights** and before the first
state write: §G.1's precedence (usage 2 > refusal 3) means a typo is always
reported before privilege. `--dry-run` renders plans and is never gated.

### B.11 Configuration, workspace resolution, and staging

**The configuration directories** (amended 2026-11-10 — the engine owns the
makepkg configuration). Two directories, auto-read, per FILE:

```
/etc/gsa/gsa.conf              baseline (root-owned, shipped by gsa-pm)
/etc/gsa/gcc-makepkg.conf      baseline, GCC flags
/etc/gsa/clang-makepkg.conf    baseline, clang flags
~/.config/gsa/gsa.conf         user override (the build user's home)
~/.config/gsa/gcc-makepkg.conf
~/.config/gsa/clang-makepkg.conf
built-in defaults              compiled in — the rung that always exists
```

Precedence is **user over baseline over built-in**. `gsa.conf` merges per
key; a `*-makepkg.conf` is SOURCED (baseline first, then the user file), so a
user file overrides assignment by assignment without repeating the whole
file. A half-populated directory is legal: a site may tune only `gcc`.
`GSA_CONF` replaces the `gsa.conf` layers with exactly one file;
`GSA_CONF_DIR` replaces the whole directory resolution with exactly one
directory (fixture and hermetic control, like `GSA_STATE_DIR`).

`gsa.conf` keys: `project`, `build_dir`, `state_dir`,
`srcdest`, `extra_cflags`, `extra_ldflags`. `~` expands to the build user's home (`SUDO_UID`'s
home when running under `sudo`, else `HOME`); an unknown key or malformed
line is an error naming file:line and key — never a silent default (usage
class, rc 2). The retired `/etc/gsa.conf` is still read (as the LOWEST rung,
with one warning per process) while `/etc/gsa/gsa.conf` is absent, and is
ignored loudly once the new file exists — §B.9 carries the row.

**The makepkg composite.** Every lane is handed
`makepkg --config <build root>/lane-makepkg-<family>.conf`, written temp +
rename (one file per family, content independent of jobs and recipe, so
concurrent lanes cannot race it). The composite is, lowest precedence first:
the built-in universal body, the built-in per-compiler body, every site file
in source order, then the engine-owned `BUILDDIR`/`PKGDIR`/`PKGDEST`/
`SRCDEST` and the lane's `MAKEFLAGS`/`NINJAFLAGS` re-asserted from
`GSA_LANE_*`, and finally the caller's appended flags (§B.11 lever, 2026-11-11
F8): `extra_cflags` emits `CFLAGS+=` and `CXXFLAGS+=`, `extra_ldflags` emits
`LDFLAGS+=` — single-quoted shell, APPENDING to the site body's value rather
than replacing it (a replacement lever would silently drop the shipped
`-march=native`/mold tuning). The appended text is part of the composite the
toolchain identity hashes (rule 6), so editing it forces the one-time clean. `/etc/makepkg.conf`, `/etc/makepkg.conf.d/*.conf` and
`~/.makepkg.conf` are NEVER sourced (`crates/gsa-model/src/makepkg_conf.rs`).
`SRCDEST` resolves through the `srcdest` key only — the environment rung and
both makepkg.conf rungs are retired. The composite's `BUILDDIR` is ABSOLUTE
by the lane contract (a relative one does not survive the fakeroot phase), and
makepkg records it plus `startdir` in every archive's `.BUILDINFO`; archives
built from identical sources under different build roots therefore differ in
that member. The engine never rewrites archive metadata — the field's meaning
and the reproducibility consequence are documented in `docs/design/build-guide.md`
("Archives record the build root").

**What the built-in bodies carry** (amended 2026-11-10, second audit). The
compiler line is `-march=native -mtune=native` — never a literal ISA, so a
body shipped to a reader is not mis-tuned for their machine while this host
still compiles for itself (it resolves to `znver5` here). Both families carry
`-fno-plt`, `-fno-semantic-interposition`, the Zen-5 alignment/vector-width
pair, `-fno-math-errno`/`-fno-trapping-math`, `-Wp,-D_FORTIFY_SOURCE=3`, a
C++-only `-fvisibility-inlines-hidden`, and `LDFLAGS` with mold, full RELRO
(`-Wl,-z,relro -Wl,-z,now`, each its own token so a recipe's single-slash
strip still matches) and RELR (`-Wl,-z,pack-relative-relocs`). The GCC-only
passes live in the gcc body ALONE — `-fipa-pta` (clang hard-rejects) and
`-fprefetch-loop-arrays` (clang accepts the spelling only to ignore it) — and
`-fira-hoist-pressure`/`-fstack-reuse=all` are deliberately absent because
they are gcc defaults at `-O3`. `FFLAGS` is gcc's; `LTOFLAGS` is `-flto=auto`
for gcc and `-flto=thin` for clang.

`RUSTFLAGS` (`-C opt-level=3 -C target-cpu=native -C link-arg=-fuse-ld=mold`)
is UNIVERSAL, not per-family: rustc's target is not a gcc/clang choice. The
link arg belongs to the same body because **cargo never reads `LDFLAGS`** — a
recipe that only runs `cargo` linked with the default bfd while every C object
in the same build went through mold. `-C link-arg` reaches rustc's default
linker driver (cc), so the mold token is the one the family bodies ship, and a
test keeps the two equal. The composite ends with
`export RUSTFLAGS` because makepkg exports only its own buildenv list
(`CPPFLAGS CFLAGS CXXFLAGS LDFLAGS`, plus `FFLAGS` through the fortran
buildenv) — without that line a child `cargo` keeps its generic target and the
body is a lie. `gsa --print-conf <family>` prints the body verbatim (§D.1), so
`gsa-pm` installs `/etc/gsa/<family>-makepkg.conf` from the binary it just
built.

A `BUILDENV` option is a REQUEST the host must be able to honour — makepkg
aborts the lane before `build()` when `ccache` is asked for and the binary is
absent (`executable/ccache.sh`) — while `gsa-pm` depends on neither ccache nor
fakeroot. ccache is a performance option (a second object cache), never a
correctness one, so the composite degrades it instead of killing the build:
its last statement rewrites `BUILDENV` to `!ccache` when the binary is not on
`PATH`. It runs AFTER every site file, so a site body may ask for ccache and a
host that can honour it still gets it; `!check` stays deliberate (a recipe's
`check()` probes upstream test suites the build does not want installed).

**Compiler selection.** `--toolchain gcc|clang` beats a record's
`toolchain=<family>` tag, which beats the PKGBUILD inference (explicit driver
markers only: `CC=clang`, `CXX=clang++`, `-DCMAKE_C_COMPILER=clang`, … — a
`clang` makedepend is not evidence), which beats the `gcc` default. Two
families with no decision REFUSE (lane reason `toolchain-ambiguous`, naming
the recipe and both markers); the lane records its decision as
`toolchain <family> (<rung>)` in the per-package log. A decided family also
exports its driver (`CC=clang`/`CXX=clang++`, or `gcc`/`g++`) to the lane
UNLESS the PKGBUILD names a driver itself — otherwise the flag body selected
the flags while the recipe still built with the host's `cc` (2026-11-11,
embedded-cross-compiler F). The build-identity
marker (§J.1) is `<family>|<compiler version line>|<sha256 of the effective
config>` — the composite's bytes plus the bytes of every site file it sources,
because the composite only names those files and a flag edit in `/etc/gsa`
must move the identity (rule 6).

*Amendment (2026-12-16, workspace resolution and update scope).* An explicit
`recipe_manifest_url` selects a catalog. Otherwise use `project` or the workspace
discovered from the current directory. The default catalog is
`https://raw.githubusercontent.com/ZhangDM-520/gsa-recipe/main/manifest.json`.
A failed catalog request never triggers a clone. Retired `recipe_dir`,
`recipe_url` and `GSA_RECIPES_DIR` inputs require external migration.
`-Sy` only refreshes pacman databases. The update actions in §B.3 and §B.4
use current managed outputs for both catalog and flat workspace selections.
**Standalone staging** (docs/plans/plan-gsa-isolation.md W4, target shapes in §C.1): a
run of standalone targets stages each as `packages/misc/<id>/` in its own
workspace under `<state-dir>/standalone/` (a marker with
`standalone = true`, one `gsa.toml` per target, the build-defaults skeleton,
and no edges). Standalone staging accepts recipes before metadata exists.
The engine recreates the staged workspace on every run. A `--dry-run` and a
run the privilege gate will refuse stage **ephemerally** under the temp dir
and clean up after dispatch — a dry run writes nothing (§B.10) and a refused
run leaves no state. The staged ids replace the run's targets and the entry
resolves its workspace as the staged one; each staged recipe tree is handed to
the build user (`own_to_build_user`, §B.10) so build-side commands may write
there. Staging failures (unreadable target, `curl` failure, unusable name) are
usage errors naming the target.

*Amendment (2026-12-22, compiler evidence before cache reuse).* Preparation
refuses an ambiguous staged recipe with `toolchain-ambiguous` and names
the markers and override choices before any identity probe or cache clean
for that recipe (rule 6). A lane that encounters ambiguity independently
retains the same reason. Dry runs report only established family evidence
(§H.2), with no compiler identity probe.

## C. Selection semantics

Vocabulary is `CONTEXT.md`'s and is normative: **recipe**, **topology record**,
**build-order edge**, **consumer expansion**, **coupled batch**, **lane**,
**run record**, **continuation**, **deferral**. The word "dependency" means a
pacman dependency and is never used for a build-order edge.

### C.1 Targets

A target may be a recipe ID (`mesa-git`), a recipe path
(`packages/git/mesa-git`), a case-variant ID (matched and reported), a pacman
`pkgname` including a split output (`zen-browser` → `zen-browser-pgo`), an
archive path (only under `-U`), or a `@` set/group name. Exact lookup only: a
typo is NEVER auto-corrected — the command fails as a usage error (rc 2)
naming the unknown reference and the nearest candidates. A selection that
resolves to zero packages (for example a roster group with no members) is a
usage error (rc 2) with the reason `selection resolved to no packages` — never
a successful no-op.

**Snapshot alias** (2026-11-09). `<id>-snapshot` is an input spelling for a
recipe whose PRIMARY (first) VCS `source=()` entry is an immutable `#commit=`
pin: a pin IS the snapshot, so the alias is derived from the source ref and
needs no topology vocabulary and no per-recipe opt-in. The recipe keeps its
own id, path, `pkgname`s and `provides=` — `<id>-snapshot` never appears in a
listing, a plan or a run record (`selection-source:` echoes the input
spelling; the continuation replays the resolved id). An exact id that ends in
`-snapshot` (`gcc-snapshot`, a real package) is resolved by the exact-id
branch first. A recipe that is not pinned is refused: rc 2 naming the recipe
and the ref it tracks (`the VCS default ref`, `#branch=main`, `#tag=v1.0`),
and a recipe with no VCS source is refused the same way. A snapshot name
whose base recipe does not exist stays the ordinary unknown reference with
nearest candidates.

**Standalone PKGBUILD input** (docs/plans/plan-gsa-isolation.md W4's distribution unit:
"sharing a package = sharing its PKGBUILD; rebuilding = gsa + the recipe, no
project clone required"). A target may also name a shared recipe directly:

- a `PKGBUILD` **file path** (only that file is staged; sibling local sources
  must be URLs — the v1 limitation is documented, not hidden),
- a **directory holding a `PKGBUILD`** (copied minus makepkg's output dirs
  `src/`, `pkg/`, `build/` and `*.pkg.tar.zst` archives at the top level), or
- a **URL** of a `PKGBUILD` (`http(s)://…`, or `file://…` for a local mirror —
  whatever `curl` speaks; only the PKGBUILD is fetched).

Each such target is **staged** as its own recipe in a one-node workspace and
the run operates on that workspace (§B.11's staging model). Workspace
references win: a token a discoverable workspace answers as a reference (the
vocabulary above) stays one even if it also names a directory holding a
`PKGBUILD` — documented recipe-path refs keep working inside the recipe
repository. A run cannot mix standalone targets with workspace references
(usage error naming both sets). Build/install/fetch/maintain runs and their
`--dry-run` plan take standalone targets; query/report verbs do not (yet) and
answer a usage error naming the limitation. The staged id is derived from the
target (directory name; the file's parent directory name; the URL path segment
before the `PKGBUILD` leaf), sanitized to the topology id charset.

### C.2 Groups and sets

Groups (`git`, `stable`, `core`, `misc`, `app`, `build-tools`) and user sets
share one `@name` namespace. A name resolving to both a group and a user set
is a configuration error named by the strict loader. User sets live in two
places and resolve as their **union** (2026-10-28, I5): the kv store's
`set:*` keys (the runtime copy `gsa -Ms --add`/`--remove` edits) and the
committed `config/sets/` files; members are deduped, existence is tracked per
source so an empty committed set still resolves, and a kv read failure is a
startup refusal (rc 3, `startup-refused`, 2026-11-14, round-2 audit
F-R2-C-06) — never a degradation to the committed half: the surviving rows are
not the whole selection, and `AGENTS.md` rule 71 forbids presenting a broken
read as absence. Group membership comes from
the topology record only (`docs/design/architecture.md`); it is never inferred from
directory names. The `build-tools` band (members dispatch before other ready
packages, never over build-order edges) and core-runs-alone are scheduler
invariants (§K.2), not selection semantics.

### C.3 Consumer expansion and ranges

A selection of X expands to X plus its transitive **consumers** — the reverse
build-order closure (a record listing B in `edges` consumes B). Prerequisites
are NOT expanded as a rule: they are assumed installed and current; bootstrap
and fresh builds use group runs. Rebuilding X cannot break what X consumes; the
ABI risk lives in X's consumers. `--leaf` suppresses the expansion and builds
exactly the named recipes.

*Amendment (2026-12-17, installed prerequisite satisfaction, revising
2026-11-11).* For recipe-local dependencies, stop at an unselected
provider when installed package names or declared provides satisfy every
requirement on that consumer edge, including version constraints. Evaluate
each consumer separately. An unrelated installed split output does not
satisfy a missing sibling. Legacy ordering edges without requirements
retain the any-installed-output rule. Explicit selections remain selected,
and `--leaf` builds exactly what was named. The addition is announced per recipe
(`note: added build-order prerequisite <id> (not installed)`), joins the
plan in topological position (§C.5), and appears in the dry run, which reads
the same installed DB as the run. An unreadable installed DB refuses (rule
71). The expansion is ONE seam applied by every verb whose selection becomes
work — the build run, its `--dry-run` plan, and `-Sw` (fetch is the "before
you disconnect" verb: fetching only the named targets leaves the build to
discover a missing source with no network). `-Sl` is a LISTING and keeps
showing the selection as given — its rows are never expanded — but it NAMES
the additions a run of the same argv would make in one footer line
(`Also fetches/builds on a run (N missing build-order prerequisite(s)): …`),
because it is the only surface an operator has before a run and a listing that
showed one package where the run fetched thirty-four is a plan/run
disagreement (R2-juno-5); the record and the fetch plan show the additions as
rows. A `-Sw` summary splits its tally into `named` (what the argv asked for)
and `added` (the prerequisites), so a failure in somebody else's package can
never be read as the operator's own, and a fetch run's verdict is never called
*advisory* while the same run exits non-zero on it (the advisory rule governs
a BUILD run's fetch-ahead, `docs/adr/0004-prefetch-advisory.md`). Pinned by
`tests/project.sh` §10 (plan, run, `--leaf`, `-Sw`, the listing footer, the
split tally).

*Amendment (2026-11-01, direction rule).* The ABI rebuild wave (`gsa-abi`'s
coupled batches and `:=` subscription terms) obeys the same direction rule:
wave members are only ever the provider's transitive consumers, plus its
*factual* consumers (recorded `:=` links and DT_NEEDED link truth —
downstream even without an edge). `abi=must` coupled-batch membership alone
never drags an upstream or lateral member into a wave: a rust-git rebuild
must not re-pull llvm-git (its batch anchor), and a lateral sibling never
rides. Rationale (owner): a package is safe as long as its own consumers are
built against its current ABI; what a package consumes is unaffected by its
rebuild. `--leaf` is no longer needed to suppress upstream pulls — it keeps
only its documented meaning (exact selection, no consumer expansion).

*Amendment (2026-11-03, movement truth).* A wave engages on a **real**
token move only. The provider's registered token SET is one abi-token per
output row of its newest built instance (a split build's outputs share the
instance, each carrying its own derived token), and a recorded `:=` token is
current when ANY shipped output still carries it — never one arbitrary
output row's token alone. A subscription row whose token is the `-`
placeholder carries no token truth (the same `-`-means-none convention as
`vcs_baseline`): it is record-less for every decision — never a match and
never a mismatch — so it can neither fire a wave by itself nor satisfy one;
the fail-toward-whole-closure rule above owns it. "No index row or no record
is no observable move" — and no writer records a placeholder (registration
derives fail-closed; the install recorder derives from the installed
surface). Pinned by `tests/gsa-abi-v2.sh` sections g/h and `gsa-abi`'s
`records_moved`/`Subscriptions::token_for` unit tests.

*Amendment (2026-11-18, exact selection includes the wave).* `--leaf` means
what §B.8 and this section have always said — the plan is exactly what was
named — and the §E.3 ABI wave is no exception. Under `--leaf` the wave is
**diagnostic**: the `abi-wave <provider> <member> <basis>` and
`abi-stale-record` rows still render (they are how an operator learns what to
rebuild), while `additions` never enter the plan, an unnamed member never
renders `refuse abi-consumer-uncovered`, and `abi=must` coupled-batch members
are suppressed with every other basis — `--leaf` is absolute. `-U --leaf`
(§B.6 amendment) means the same for an install from archives: nothing is
staged beyond the named archives. The wave's own computation is unchanged and
a NON-leaf run keeps the §E.3 refusal. One decision site:
`gsa_abi::WavePlan::exact`. Pinned by `tests/gsa-abi-v2.sh` sections h/i and
`tests/abi-batch-policy.sh` B1/B5.

Ranges (`22..38`, `22..`, `..15`) index the **selection** in build order after
expansion, exactly as the `-Sl` listing prints them. A range requires a
selection to anchor it; a bare range is a usage error. A range that runs past
the selection's end is clamped to it and ANSWERS with a note naming the clamp
(owner decision 2026-11-11) — never a silent shrink; a start past the end or a
reversed range is a usage error. Group runs may cross
groups through consumers (`-S @git` may add `app` consumers via `glib2-git`);
the union of multiple targets/groups is deduplicated before sorting.

*Amendment (2026-11-14, the announced expansion describes the surviving
rows).* The plan's `selection expansion=consumers added=N of=M` row (and the
human `consumer expansion added N of the M selected packages` sentence) counts
over the rows the selection **carries** — after the §C.4 prompt filter and
after a §C.3 range slice — never the pre-range closure. A range selects members
of an already-expanded listing, so reporting the closure's expansion beside a
sliced plan claimed an expansion the plan did not contain (`added=318 of=652`
next to `packages=5`). Additions that are not consumer expansion — a §C.3
missing build-order prerequisite, an ABI wave member (§E.3) — never enter
either number. Pinned by `tests/dashboard.sh` §P8 in both directions (a range
whose survivor is a seed is silent; one whose survivor is a consumer reports
`added=1 of=1`).

*Amendment (2026-12-16, managed consumer expansion).* Expand transitive
consumers through recipes with current GSA ownership. An installed stock
package, a cached archive or an IgnorePkg entry alone cannot qualify a consumer.
Explicit seeds remain selectable. Missing build prerequisites follow §H.2.
The installed system remains visible for ABI checks. `-Sl` reports consumers
skipped for lack of current ownership. The run omits them silently.
*Amendment (2026-12-22, shared build planning).* Live builds and dry runs
share the ordered startup decisions for installed-world evidence, selection,
build root, `--with` repository membership, missing prerequisites, external
prerequisites and the ABI wave. A shared refusal preserves the plan at the
first failed phase and exits 3 (§G.1). Archive acquisition and validation,
review consent, staging and host or build checks are live effects. A dry
run describes the repository and cache evidence without downloading. The
ABI wave reads existing state without creating directories and refuses
broken state paths (rule 71).

### C.4 The `app` prompt and `app-cluster` rows

An `@app` build or `--dry-run` on a TTY prompts to multi-select before the
normal pipeline runs: all unchecked + Enter = the whole group; any checked =
only those; `q` (or EOF) aborts with a REFUSAL — rc 3, reason
`prompt-declined` (owner decision 2026-11-11: the argv was valid, the operator
said stop). The menu redraws in place when the terminal can take ANSI control
(`TERM=dumb` appends instead) and its lines are fitted to the terminal width.
Only the `@app` GROUP's
contribution prompts — a positional app member (or an app member seeded
through any other target) is never prompt-filtered (fish-era `test "$g" =
app` rule), and an app member named both ways survives an unchecked row. An
abort is exactly ONE error line carrying its reason (`app selection aborted`,
or `app selection aborted (input closed)` on EOF). A non-interactive run —
non-TTY stdin or stderr, `CI`, or `--machine` (`prompt::interactive`) — and
every listing take the whole group silently. Records carrying the same `app-cluster=<name>`
tag present as ONE row (toggling checks the whole cluster; "N checked" counts
rows). The prompt is a FILTER in front of the normal pipeline: whatever it
returns becomes the group's contribution to the selection, and every later step
(expansion, sort, ranges, lanes) is the ordinary path. Filtering never
renumbers anchors: rows keep their positions in the unfiltered closure, a
filtered run prints gaps, and ranges address those positions (owner directive
2026-10-08). Cluster presentation is presentation only — the packages stay
separate in listings, the run record, ranges, and lanes.

### C.5 Build order

The order is one topological sort over the build-order graph. Plan, listing,
run-record and range order all share it. The `build-tools` dispatch band changes
when a ready package is dispatched, never the order the record reports.

*Amendment (2026-12-26, documenting local query routing).* Commands that need
recipe topology validate it and report cycles and malformed records. Help and
local-only operations such as `-Q`, `-Qs`, `-Ql`, `-Qo`, `-Qd`, `-Qp` and
`-Qr` can run without loading topology. `-Qb` also uses the local archive index
directly when it can answer the request there.

---

## D. Hidden test seams and stub conventions

Hidden seams are argv shapes that drive production code paths without a build.
They are excluded from `gsa --help`, excluded from the continuation table
(never mirrored — a continuation must never replay one), and reject invalid
invocations with rc 2. Most are callable only by fixtures.

Two are **shipped interfaces**, not fixture affordances: `--print-conf` and
`--print-completion` are run by `gsa-pm` at package time, and `--complete` is
run by the completion wrappers on every TAB. The installed surfaces depend on
them, so they carry the same rc-2 contract for a bad argument and one extra
clause of their own: `--complete` answers rc 0 on every *runtime* failure
(fail-soft, stated in its row) because a shell must never render a diagnostic
into a prompt.

**A `--print-*` seam is half a feature; the shipped file is the other half.** A
seam whose verb is `--print-*` produces text that `gsa-pm` must package — the
removal of that `install` step leaves the seam correct, its fixtures green and
its surface absent on every host (2026-11-11: the completion wrappers shipped
to nobody, engine ADR 0006). Enforcement lives in the recipe repository's
battery, which runs the real `package()` against the installed engine and
requires each such file to be byte-identical to the engine's own output.

### D.1 Hidden seam set (v2)

| Seam | Shape | Contract |
| --- | --- | --- |
| `--install-decide` | `gsa --install-decide <checked\|force> <archive…>` | prints decision rows (§E) on stdout and touches nothing else: no pacman, sudo, flock, or makepkg. rc 0 plan / 1 refusal / 2 bad usage |
| `--lane-job` | `gsa --lane-job <pkg> <result-path> <jobs> <flags…>` | the lane child entry: one package, one result file. Positional payload, control characters rejected, invalid flag/job rejected with rc 2 and a message naming the argument. Writes exactly one result row through the typed codec (§F.2) |
| `--build-history-user` | `gsa --build-history-user [merge]` | build-user-only helper for the supervisor. Reads the user's history to stdout or merges versioned samples from stdin under a file lock |
| `--fetch-job` | `gsa --fetch-job <pkg> <result-path> …` | live (`docs/plans/plan.md` §2.1): one-shot fetch child, `makepkg --verifysource` as the only fetch/verify engine. Publishes `ok\|failed\|skipped` + kebab reason (`not-a-candidate`, `vcs-only`, `verify-failed`, `sig-key-unknown`, …) — the vocabulary and the stage-aware classification rule are `docs/adr/0004-prefetch-advisory.md`. Advisory: it never writes a run-record row and never changes the run rc (`docs/plans/plan.md` §3.3) |
| `--stale-lock-check` | `gsa --stale-lock-check` | the production lock probe without a run, for BOTH locks a run must take: `db.lck` (`db-path:`/`lock:`/`status:`/`holder:`, holder identification via `/proc/*/fd`, never `db.lck` deletion) and the §K.3 run lock (`run-lock:`/`run-status:`/`run-holder:` — absent/free/held, the holder's pid and whether it is a live gsa run, and the exact `rm` for a genuinely stale lock; the state root resolves through §J.3's ladder, no flag). The `db.lck` rows are byte-identical to the pre-2026-11-15 probe; the run-lock rows follow them and never change the `db.lck` verdict |
| `--local-db-check` | `gsa --local-db-check [health\|runs]` | the production pacman local-DB health probe without a run (`health`, the default) or a run-history dump (`runs`); `--state-dir` applies |
| `--install-register` | `gsa --install-register <conf> <subject> <names…>` | the IgnorePkg registration write path in isolation, including its bounded `db.lck` wait |
| `--register-ignorepkg` | `gsa --register-ignorepkg <conf> <names…>` | the one-shot IgnorePkg backfill in isolation (the public verb is `gsa -Mi --backfill`; the seam stays for fixtures and for an engine older than the verb) |
| `--qa-check` | `gsa --qa-check <name> …` | run exactly one QA check (today `--audit-lint <family>`); the check registry's single-entry point |
| `--build-identity` | `gsa --build-identity <gcc\|clang>` | prints the canonical identity the marker records (§B.11/§J.1), with the config digest excluding the generated package ownership stamp. Fixtures can stage this value as a current marker. rc 0 / 2 bad family / 3 unreadable config |
| `--print-conf` | `gsa --print-conf <gcc\|clang>` | prints the built-in per-compiler makepkg body verbatim, which is what the composite embeds. `gsa-pm` writes it to `/etc/gsa/<family>-makepkg.conf` at package time, so the shipped baseline is the binary's own text (no copied flag list to drift). Reads nothing, mutates nothing. rc 0 / 2 missing or unknown family |
| `--complete` | `gsa --complete <words…>` | shell completion, advisory and **fail-soft**: the words are argv after the program name and the LAST one is the partial token (it may be empty). Prints `value<TAB>description` per candidate, or the single line `#mode files` when the position is a path the shell should complete itself. **Always rc 0**, and silent on every failure — an unavailable source contributes no candidates and other sources can still answer. That is the one deliberate exception to the unreadable-is-not-an-absent-file rule (rule 71): completion decides nothing, so it may not decide to fail. Reads only the sources for the requested position. Never writes engine state, locks pacman or needs root. Catalog completion may refresh the user cache |
| `--print-completion` | `gsa --print-completion <fish\|bash\|zsh>` | prints the completion wrapper for one shell, which `gsa-pm` installs (`fish/vendor_completions.d/gsa.fish`, `bash-completion/completions/gsa`, `zsh/site-functions/_gsa`). The wrapper carries **no grammar** — it forwards the command line to `--complete` — so a shipped completion cannot drift from the binary, for the same reason `--print-conf` exists. rc 0 / 2 missing or unknown shell |
| `--seam-roster` | `gsa --seam-roster` | prints the text-producing seams (`TEXT_SEAMS`: `--print-conf`, `--print-completion`) one per line, so `gsa-pm`'s packaging battery can diff its roster against the engine's and fail when an engine seam ships unpackaged. Reads nothing, mutates nothing, needs no workspace. Deliberately not named `--print-*`: that name would make this seam owe a shipped file of its own. rc 0 / 2 arguments given |

*Amendment (2026-12-18, query argument completion).* `-Qi`, `-Ql`, `-Qs` and
`-Qd` offer installed names with pacman's displayed version as the description.
`-Qd` honors `--config`. `-Qi` merges recipe references, keeping the installed
version on a name collision. `-Qa` offers recipe references, `-Qg` offers
groups and project sets with optional `@`, and `-Qb` offers retained recipe
IDs with the last registered live version from the selected state root.
`-Qo` and `-Qp` delegate paths to the shell. Bare `-Q`, `-Qu`, `-Qr` and
`-Qt` offer no positional arguments. Descriptions never enter the argument.

*Amendment (2026-11-25, short-cluster completion).* A lone `-` in the first
token offers the action families and `--help`. A family prefix in that same
token offers its described short-cluster extensions. After whitespace, short
letters are no longer candidates. Wrappers still forward the partial token
unchanged, and flag completion reads no workspace data.

*Amendment (2026-10-14, cutover gap G10 — the `--lane-job` flags payload
grammar).* `<flags…>` is the makepkg argument set the lane forwards verbatim
(job flags included — `GSA_BUILD_JOBS`/`MAKEFLAGS` shaping happens before).
Each token is validated by `gsa-build::makepkg::check_flag_payload`: non-empty,
no control characters, short flags `-<alnum…>`, long flags `--<name[=value]>`
(name `[a-z-]+`, value free of control characters), and the three
verification-bypass tokens `--skipchecksums`, `--skippgpcheck`, `--skipinteg`
are **forbidden anywhere in `gsa`** (§A.3.4/§L.8) — a payload carrying one is
a usage error naming the argument (rc 2), never a build.

### D.2 Stub-knob convention

`GSA_FAKE_*` names belong to FIXTURES, never to the engine. Every knob a stub
reads is declared in the vocabulary table of the fixture library
(`tests/lib/fixture-lib.bash` today; its v2 successor keeps the same role) and
added there in the same change that introduces it. The engine's own inputs are
exactly the `GSA_*` roster in §B.8; `GSA_BUILD_JOBS` is engine output. A
fixture must never need a new engine-side knob to express a scenario — the
scenario is expressed with a stub (this is the rule the house fixtures already
follow). Fixtures remain bash, non-mutating, `$TMPDIR`-scoped, parallel-safe,
and discovered by the runner; the v2 `rr_*` successor parses the `format: 2`
block and derives expectations from its rows rather than prose.

---

## E. Decision rows and the rc contract

### E.1 One decision, one seam

The install decision is computed ONCE, as typed rows, by one function
(`AGENTS.md` rule 20). Rendering and execution never re-decide. The hidden
`--install-decide` seam prints exactly those rows. Transactions are `pacman -U`
subprocesses; a future libalpm executor must consume the same rows without
changing them.

### E.2 Row grammar

```
<pkgbase> <decision> <reason…>
```

One row per archive candidate, in plan order, full rows (never
exceptions-only), single spaces between the first two fields; `<reason…>` is
the remainder of the line (a kebab reason key, optionally followed by detail).
This framing replaces the tab-framed `plan_row` codec of `build-all.fish`;
fixtures parse fields positionally with the reason as the remainder, as the
run-record rows do.

*Amendment (2026-10-14, cutover gap G1/§E.2).* "One row per archive
candidate" is one row per candidate **finding**: a candidate with several
findings — several PGO hits, a PGO refusal stacked on an ABI refusal —
carries several rows sharing its subject (code truth:
`gsa-install::decide`; the fixtures pin "a refusing PGO/ABI candidate emits
several"). The seam keeps that granularity; the run record collapses it per
subject (§H.2, same date).

### E.3 Row vocabulary

| Decision | Meaning |
| --- | --- |
| `install` | the archive clears every gate and joins the transaction |
| `skip` | deliberately not transacted, with a named reason — `already-current` (checked mode: exact version installed with an install date not older than the archive), `not-newer` (checked mode: the installed version is strictly newer than the archive, ordered by `vercmp`; a checked `-U`/`-S` never downgrades and `-Uf`/`-Sf` is the escape hatch — added 2026-11-11), `skip-built`/`freshness-waived`/`abi-provider-waived` installs of a skipped build (the archive still installs) |
| `refuse` | fail-closed: this row and everything downstream of it abort before any `pacman` call. Reasons include `empty-list`, `pgo-*` (baked profiling destination), `abi-soname`, `abi-consumer`, `abi-consumer-uncovered` (a moving/removed soname provide with a linked consumer outside the transaction — rule 25(d)), `abi-stock-pinner` (an out-of-tree package pins the moving provide exactly — 2026-10-14 amendment: named here as the code emits it, `gsa-abi::rows::abi_refusal_rows`), `partial-set`, `unreadable-pkginfo` (rule 25(h) + rule 71: unreadable archive metadata never becomes a clean skip — added 2026-11-14), `discover-failed`, `plan-failed`, and any `severity: refuse` QA keyword (§E.4) |
| `noop` | nothing to do and that is not a failure — `empty-list` under `-Ua` |
| `parked` | **new**: the package is parked — `waits-on-failed` (cone-stop) or `waits-on-deferred` / a deferral reason (`anchoring-refused`, `upstream-unverified`, `source-unfetchable`). The seam neither installs nor refuses; the row records the park |

*Amendment (2026-11-18, the `--leaf` exemption).* `abi-consumer-uncovered` is
the §E.3 under-coverage refusal for a wave the run CARRIES. Under `--leaf`
(§C.3 amendment, same date) the wave is diagnostic: no row is emitted for a
member the operator did not name, and a NON-leaf invocation of the same argv
still refuses by name. Pinned by `tests/gsa-abi-v2.sh` §i's control and
`tests/abi-batch-policy.sh` B2/B3.

*Amendment (2026-11-20, the wave reads the same installed world).* A token
move's wave is intersected with the installed world ∪ the run's planned set —
the §C.3 amendment's one derivation, applied inside `gsa-abi` because the wave
recomputes its own closure and a selection filter cannot silence it. A direct
topology consumer absent from both is not a seed; because it can never hold a
`:=` record, it also no longer counts as an unrecorded LIVE consumer and cannot
engage the fail-toward-whole-closure fallback; and the wave's closure drops it
along with every transitive consumer reached through it. This is what keeps
`wave.additions` from re-adding the consumers §C.3 just filtered out. A member
the operator named, or one already in the plan (a §C.3 prerequisite), stays in
scope; `--leaf` keeps the wave exact/diagnostic (§C.3 amendment 2026-11-18).
An unknown world keeps the old over-expansion answer (rule 25(c)). The skip is
silent (owner decision 2026-11-20); `-Sl` is the operator's surface. Pinned by
`gsa-abi`'s `wave_pipeline` cases (absent consumer, absent transitive
consumer, named consumer, unknown world).

*Amendment (2026-11-20, `--with`: transaction membership for out-of-tree
consumers).* Coverage stayed `transaction membership ∪ in-run repair`, but an
installed OUT-OF-TREE package could be in neither — `-S` transactions carried
only engine-built archives, and `-U` needs consumer archives that cannot exist
before the provider installs, so a soname move was unhealable through the
engine (issue #6). `--with PKG` (§B.8) admits the named repo archives to the
ONE `pacman -U`: the one `pkgname` each archive carries (NEVER its `pkgbase` —
`pacman -U` installs that archive alone, so a split sibling's alias would grant
coverage for a package the transaction never touches) joins the gate's
transaction MEMBERSHIP — one coverage class, carried with provenance
(`tx_names` = this install's own archives, `with_names` = the operator's)
because the installer's name registration may only claim the archives it owns
while the gate must see the whole transaction. `Plan::with_used` reports which of them the gate
actually needed, so a step transacts them only where the coverage was granted. Admission is never an assertion: every `DT_NEEDED` of a
`--with` archive must resolve against the transaction's shipped files ∪ the
post-transaction host, and never through the generation this transaction
removes (the installed DB still answers for the file that is about to
disappear); a `Depends` pinning the removed generation refuses too. Both emit
`refuse with-unresolved <archive> <member> <soname>` (or `… pin <dep>`).
Every resolved member is announced once when it resolves, and a member a
given step did not need joins nothing — `with_used` is per transaction (a
later provider may still need it), so there is no per-step row to repeat. When a refusal stands on
out-of-tree names, the gate names the repair: `refuse abi-stock-upgrade
<name> <installed-ver> <repo-ver>` rows plus two notes (`stock upgrade
available: <name> <installed> -> <repo>` and `transact the stock upgrades
with --with <names>`), because a step's refusal rows collapse to the first
reason in the record. The hint is advisory, never downloads, and never
promises a member the gate would refuse: its `Verified` state is the
`--with` acceptance itself (`with_old_pins` plus `with_unresolved` over the
plan's own exclusions, shipped bytes and installed DB), so a repo version
whose cached archive the gate would refuse is named WITHOUT the row and
without the `--with` advice. Only a strictly NEWER repo version is an upgrade
(a local build ahead of the repo is not), and a repo read that fails yields
nothing for THAT name while the other stranded names keep their hints
(`pacman -Si known unknown` prints the known block and exits non-zero).
Pinned by `tests/with-stock.sh` and `gsa-install`'s `decision_rows` `--with`
cases.

*Amendment (2026-11-11, did pacman run?).* A checked same-version skip keeps
the §E.3 decision row exactly as above (`skip already-current <v>` /
`skip not-newer <v>`), and the RUN RECORD's outcome row names the class under
one key: `skipped-current already-current <v>` or `skipped-current not-newer
<v>`. A decision row that carries no evidence still names its class —
`skipped-current already-current` with no version — so the key is never
followed by an empty field. A record therefore answers "did the transaction
run?" from one reason prefix — `ok` means it did, `skipped-current` means the
plan stood down — without the reader knowing the skip vocabulary. Pinned by
`tests/gsa-install-v2.sh` §d and `gsa-cli::install`'s unit tests.

*Amendment (2026-11-15, the install announcement).* The checked comparison is
**version and dates, never content**: an installed version identical to the
archive's stands down only when the local-DB entry's install date is not older
than the archive's mtime, and a strictly newer installed version stands down
under `vercmp`. A same-version rebuild writes a NEW archive whose mtime is
later than the installed entry, so it installs — that is rule 11 working, and
`gsa --help` states it in those words rather than implying a byte comparison
(a blind reviewer read "identical" as a content hash and reported the install
as a defect).

Because `-S` records per-package BUILD rows (`build-install ok`), the decision
rows it computes never reach the record, and a transaction and a stand-down
used to reach the operator as the same silence. Both now owe ONE
**announcement** per decided archive — a rendering of that subject's decision
row beside the archive's own `.PKGINFO` identity, computed once at the seam
(`gsa_install::announcement`) and emitted as the typed
`SupEvent::Archive`:

- console: `<glyph> <decision> <pkgname> <version> <archive>` plus
  `( <detail> )` when the row's reason is more than a bare `ok` (`✓` install,
  `·` skip — §L.9's word-and-glyph rule);
- machine stream: `INFO install decision=<d> pkg=<name> version=<v>
  archive=<path> reason=<detail|->`.

Neither is a run-record row and neither bumps `format`: the record's
per-package row keeps the build reason (§H.3) and the plan row keeps the
action PLANNED before dispatch (§H.2), while the announcement is the "did this
touch `/usr`, and with which bytes?" answer both of those lack. One
announcement per `install`/`skip` row — a `refuse` plan aborts before any
`pacman` call and announces nothing (rule 25(h)). Pinned by
`tests/gsa-install-v2.sh` §b (one announcement per transaction, and a
stand-down run that announces `skip … already-current` for every archive and
transacts nothing) and `gsa-cli::render`'s vocabulary tests.

*Amendment (2026-10-14, gap G1 — the repair surface).* In-run repair
coverage (rule 25(d)) never adds a decision kind: when the ABI gate's
`abi-consumer`/`abi-stock-pinner` refusal is suppressed because the consumer
is scheduled later in the same run (`DecisionContext.later_installs`), the
provider's plan row carries `repair <consumer> <provider-id>` detail in its
open REASON, and the provider's install stages the consumer's forced-rebuild
marker (`<state>/abi-repair/<consumer-id>`) before the transaction. The seam
itself stays order-blind (`--install-decide` takes no run order), so its rows
for that state are the refusal rows. Write half landed 2026-10-28 — see §M
(c). *Conformance note (2026-10-28, F1/F2/F4):* the coverage exception is
real and conditional — refusal rows exist only while a linked consumer is
stranded (consumer coverage = same transaction OR later in-run install;
out-of-tree pinner coverage = the same transaction only); workspace pinners
stay the `abi-consumer` class, never `abi-stock-pinner` (that class is
out-of-tree by this table's definition).

### E.4 QA gate line

Every QA check declares `name`, `scope` (`recipe|topology|host|install`),
`severity` (`report|refuse`), and a stable keyword. **`report` is the default.**
A `refuse` check emits `refuse <keyword>` decision rows and can stop an
install; the existing fail-closed classes above are `refuse` by construction. A
new `refuse`-severity check must state in its change why `report` is
insufficient. Audit lints (`gsa -Ma`) stay **report-only by contract**
(`CONTEXT.md` "Audit lint"): an audit run never refuses anything and exits 0;
gating happens in fixtures.

*Amendment (2026-12-21, ABI coverage and transaction diagnostics).* The
normal install-run QA report omits `abi-closure` findings whose only evidence
is missing workspace provider coverage. Explicit audits (`gsa -Ma` and
`gsa --qa-check abi-closure`) retain the full recipe lint. The run report
and its machine finding count use the same finding set.

The pacman pre-transaction ABI hook warns with `need-rebuild <package>
<soname>` when an incoming provider would strand an installed consumer that
remains in place. These rows contribute no fatal findings. A missing required
runtime link in an incoming package still fails the hook, with
`AbortOnFail` taking effect before pacman changes files. The existing
local-file (`-U`) stand-down remains. ALPM's package target list supplies
names only. The hook selects from cached archives by name and modification
time. It reports missing or unreadable archives as incomplete coverage and
identifies the selected archive when multiple candidates exist. ALPM supplies
no authoritative transaction version.

*Amendment (2026-12-22, ABI exclusion evidence).* Topology, install, audit
and the native hook share the strict `id|reason|review-by` registry parser.
In the hook, an absent optional registry is empty. An unreadable or invalid
registry emits a diagnostic and grants zero exclusions. Incoming-link failure
and retained-consumer warnings keep their transaction dispositions (rule 78).
The hook matches path-style links by basename and allows numeric tails on
unversioned targets. Engine and QA matching uses literal targets and the
existing SONAME stem rule. Dependency lookup for an absolute link still uses
its exact path.

### E.5 rc contract (decision seam)

- **0** — a plan was produced and contains no `refuse` row (`install`, `skip`,
  `noop`, `parked` rows may all be present).
- **1** — the plan contains at least one `refuse` row. The full plan is still
  printed. A refusing plan is pacman-free end to end (rule 25(h)).
- **2** — bad usage (unknown mode, malformed archive argument, unreadable
  argument list).

`parked` alone never yields rc 1: parking is a deferral-class event (§I.3),
not a safety refusal. The seam never defers by itself — deferral originates in
the build path (rc 99) and is *reported* here as `parked`. The seam refuses
when a safety/completeness gate fails for an otherwise installable archive; it
reports `parked` when no trustworthy archive or no valid install position
exists at all.

---

## F. Outcome vocabularies

### F.1 Lane outcome codes (process boundary)

| Name | Code | Meaning |
| --- | --- | --- |
| `ok` | 0 | built (and, for `-S`, its install succeeded) |
| `failed` | 1 | build or its install failed |
| `parked` | 98 | **new**: the lane child stood down before building (spawn-to-build race after its cone was parked); nothing was built |
| `defer` | 99 | non-failure park: `anchoring-refused`, `upstream-unverified`, `source-unfetchable` (the only paths that emit it) |
| `lost` | 125 | reap anomaly: the child vanished without a publishable result |
| `hup` | 129 | killed by SIGHUP during teardown |
| `int` | 130 | killed by SIGINT |
| `term` | 143 | killed by SIGTERM |

Codes are stable wire values; names are the typed enum. `parked` (98) is the
cone-stop state crossing the boundary; a package parked before dispatch never
gets a lane and appears only as a run-record row (§H).

*Amendment (2026-10-17, teardown classification + receipt discipline).*
`lost` (125) is the **non-teardown** reap anomaly only. In an interrupted
run, a lane that dies without a publishable result during teardown settles
`interrupted-mid-build` under the interrupted signal's code — the no-result
branch now matches the long-standing late-result rule — while a vanished lane
in a run that was never interrupted still settles `lane-lost` (125). And a
lane child now acts on its signal receipt: it never spawns makepkg under a
pending receipt and TERMs its own makepkg on receipt mid-build (§K.3's
one-TERM-per-group discipline is the supervisor's group sweep; a lane
signalling its own child is not a second group TERM).

Run-record per-package statuses are a second, coarser vocabulary
(`succeeded|failed|deferred|parked|never-started|interrupted`, §H.3); the
mapping from lane code to status is total and defined in §H.3.

### F.2 Wire rule

1. **Typed codec.** A lane outcome crosses the process boundary ONLY through
   the codec: enum + reason key + duration → one line
   (`v2 <pkg> <code> <dur> <reason…>`), and back. No hand-built rows, no
   string comparisons on names in the dispatcher. A line that fails validation
   (unknown version tag, unknown code, control characters) is rejected and
   mapped to `lost 125` with a loud diagnostic naming the file — never
   silently accepted.
2. **Atomic publication.** Each lane child writes its result to a temp name in
   the same directory (`<result>.tmp.<pid>`) and publishes with `rename(2)`.
   Readers must ignore non-final names and must tolerate exactly one final
   result per lane; a second publication is a reap anomaly (`lost`).
3. **Round-trip.** encode→decode is an identity on valid outcomes (property
   test, `docs/plans/plan-native-pm.md` §9); decoding must fail closed, never guess.

---

## G. Exit codes

### G.1 Run-level

| Code | Class | Condition |
| --- | --- | --- |
| 0 | success | every selected package `succeeded` (including skip reasons); no `failed`, `deferred`, or `parked` row |
| 1 | build failure under `--fail-fast` | ≥1 `failed` row and dispatch stopped (drain completed) |
| 2 | usage error | bad flags, unknown reference/typo (with nearest candidates), invalid range, **empty selection** (`selection resolved to no packages`), malformed config record or `gsa.conf` layer (§B.11), a standalone-target refusal (mixed with workspace references, query/report verb, staging failure — §C.1) |
| 3 | refusal | the run refused to start or aborted at a fail-closed gate: privilege refusal (§B.10 — not root, no build user, or `-Mm` under root), preflight (`sudo cannot install non-interactively`), integrity stop (published checksum mismatch — `docs/design/build-guide.md`), **a host prerequisite a build cannot start without is absent** (`fakeroot` off the PATH a lane inherits; reason `host-prerequisite-missing`, §H.3), install refusal (a `refuse` decision row reached execution), confirmation gate (`-Mcc`/`-Mccc`/`-Mm` on a destructive plan without `--noconfirm`: plan printed, `confirmation-required` — §B.7), **the operator declined a prompt** (`q`/EOF at the `@app` or build-dir dialogue; reason `prompt-declined`, §C.4) |
| 4 | parked-cone-with-failures | **cone-stop (default) run with ≥1 `failed` row** — dispatch continued with unrelated work; parked rows may be empty when the failed package is a leaf |
| 5 | deferral-only | ≥1 `deferred`/`parked` row and no `failed` row (extension of the six-class list; preserves "a deferral exits non-zero" without claiming a build failure) |
| 130 | interrupted | a signal terminated the run; the outcome is reported and the record is saved |

**Precise answer for the cone-stop case:** a cone-stop run in which at least
one package failed and others succeeded returns **4** — not 0 (a failure
happened), not 1 (that code means dispatch stopped). This holds whether zero,
one, or many packages were parked.

Precedence on a completed run: usage (2) > refusal (3) > failure (4 or 1 per
policy) > deferral-only (5) > success (0). An interrupted run exits 130
regardless of earlier failures; the record still carries them.

### G.2 Per-package lane codes

The lane codes of §F.1 (0, 1, 98, 99, 125, 129, 130, 143). A lane's exit code
IS its outcome code; the codec carries it, and the dispatcher never infers an
outcome from prose or log content.

---

## H. Run-record machine block — `format: 2`

### H.1 Invariant (kept from ADR 0003)

ONE run record — plan + per-package outcome rows + continuation — is computed
once, as one typed structure, and rendered three ways: the streaming dashboard,
the prose summary, and the machine block. The three renderings are views of the
same rows. Live human output ends with the prose outcome summary. Machine
mode (explicit `--machine` or captured stdout, §L.9) prints the record block
on stdout, including for interrupts and preflight refusals. Explicit
`--dry-run` plans include the proposed record in either mode. History inspection with `gsa -Mh --show <run-id>` prints the stored
record in either mode. Human diagnostics use the markers in §L.9.

*Amendment (2026-12-16, database refresh).* A standalone `-Sy` delegates
to pacman and emits no per-recipe plan, sync event or run record.

**One deliberate amendment to ADR 0003:** the record is now also *persisted*
into the side-car run history (§J.2, `gsa -Mh`), because the side-car DB owns
run history by owner decision. Persistence is storage of the same structure,
not a fourth derivation. `docs/adr/0003-run-record.md` must record this
amendment (§L).

*Amendment (2026-11-15, the stored row names its grammar — R2-vera-11).* The
stored row carries `"format":<n>` beside `"op"` and `"record"`, written from
the ONE literal that renders the block (`gsa_model::RECORD_FORMAT`), so a
reader reconciling a stored line against the rendering has a single authority
and the two can never disagree. Before this amendment the store held no marker
at all while every live rendering announced `format: 2`: after a bump, an old
row and a damaged one were indistinguishable, and re-rendering an old row
through the new grammar was a guess presented as a re-render.

- **A row naming a grammar this build does not render is REPORTED, never
  reinterpreted.** Deserialization is the gate, so the marker rides the store's
  existing corruption tolerance: `-Mh` names the row (`corrupt-row runs …` /
  `record format <n>`) and keeps the readable rows, while the verbs that would
  renumber over the hole — `--show`, and `--prune` — refuse with the store's
  refusal (rule 71: an unreadable row is not an absent one).
- **An ABSENT marker reads as the current grammar**, because the history store
  was created at `format: 2` and no other grammar has ever written to it (§M
  gap 4's adoption width, `docs/plans/plan-native-pm.md`). Legacy rows
  therefore keep rendering unchanged; nothing is rewritten in place.

Pinned by `gsa-state`'s `runs::tests::a_stored_row_names_its_record_format`,
`a_row_written_in_another_grammar_is_reported_never_reinterpreted`,
`a_row_written_before_the_marker_reads_as_the_current_grammar`,
`gsa-maint`'s `history_and_hygiene::a_foreign_format_history_row_refuses_the_verbs_that_must_not_guess`,
and `tests/gsa-maint-v2.sh` §g.

### H.2 Grammar

```
block   = "--- run record begin ---" NL
          *scalar                       ; key: value, fixed keys first
          "--- plan ---"      NL *plan-row
          "--- outcome ---"   NL *outcome-row
          "--- continuation ---" NL *continuation-line
          "--- run record end ---" NL
scalar  = key ":" SP value NL           ; key = [a-z0-9-]+, value = rest of line
plan-row     = pkg SP plan SP reason… NL
outcome-row  = pkg SP status SP rc SP dur SP reason… NL
continuation-line = key ":" SP value NL
```

Scalars (fixed order): `format` (`2`), `selection-source`, `order`, `lanes`,
`normal-jobs`, `core-jobs`, `intensity`, `outcome`, `rc`. Extension scalars may
be appended after the fixed set without a format bump. Values never contain a
newline or a line starting with `--- `.

*Amendment (2026-11-11, record truth).* Four extension scalars name the
compiler and the wall clock: `toolchain:` (`gcc`/`clang` when the WHOLE
selection resolved to one family, `mixed` when recipes disagreed, `-` for a
record that built nothing), `toolchain-identity:` (that family's
`<family>|<version>|<digest>` identity, rule 6, or `-` — a dry run names the
family it would use and probes no compiler, so its identity is `-`),
`started:` and `ended:` (epoch seconds the run began and the record closed;
`-` when unknown). `-Mh`'s listing row carries `started=<epoch|->`, and
`--show` re-renders the stored scalars with the rest of the block. Records
persisted before this amendment deserialize with all four absent and render
`-`; nothing else in the block moved, so these are additive (§L.2). Pinned by
`tests/run-record.sh`.

*Amendment (2026-12-22, unresolved compiler evidence).* The build selection's
`toolchain:` is `gcc` or `clang` when every recipe resolves to that family,
`mixed` when all resolve and both families are present, and `-` for an
empty selection or one with unresolved evidence. A live startup refusal
that built nothing leaves both fields unset. Only a live run with a uniform,
established family may populate the build identity in `toolchain-identity:`.
The wire fields and format are unchanged.

*Amendment (2026-10-14, cutover gap G2 + budget conformance).* Three
tightenings of this grammar, all code truth (`gsa-model::RunRecord::
render_machine`, `gsa-model::RunOutcome`, and the strict `format: 2` parser
`tests/lib/rr-v2.bash rr2_body`), recorded here rather than invented in the
parser:

1. **Budget scalars are always non-negative integers.** `lanes`,
   `normal-jobs` and `core-jobs` are integers — never `-`. A record whose
   run resolved a budget renders that plan (a dry-run plan record, a build
   record, a pre-dispatch refusal); a record that never resolved one (`-U`
   transaction records, fetch-only records) renders `0`. (2026-11-11, F14: a
   dry run used to render `0`, which hid the plan it accepted a budget for.)
   `-` remains valid ONLY for a row's `rc`/`dur`.
2. **`selection-source:` grammar** (previously example-only):
   `sets=<targets,…|-> leaf=<yes|no> range=<ranges,…|->`. The `leaf=no`
   VALUE is a value, not a flag spelling — see §B.8's `--leaf` mirroring.
3. **`outcome:` vocabulary (gap G2, previously opaque):** `planned` (dry
   run), `success`, `refused`, `failed`, `deferral`, `interrupted`. A new
   outcome value is a grammar change (§L.2) and lands here in the same
   change.

**Rows are now first-class** — plan rows, outcome rows and the continuation
section coexist with distinct column grammars. That is why this is a new
format: in `format: 1` any non-scalar line was a package row, so a plan or
continuation row would have poisoned the row stream (`tests/lib/fixture-lib.bash`
`rr_rows`).

Plan row `plan` values: `build`, `build-install`, `install`, `fetch`, `skip`
(reason `skip-built`/`freshness-waived`/`abi-provider-waived`), `parked`
(reason `waits-on-failed`/`waits-on-deferred`), `refused`, `noop`. Rows are
full (one per selected package), in topological order.

*Amendment (2026-10-14, cutover gap (a) — multi-row candidates).* "One per
selected package" is normative for the record even when the decision seam
produced several rows for one package (§E.2's per-finding rows): a `-U`
record **collapses per subject** — one plan row and one outcome row per
package, `order` free of duplicates (the strict parser rejects duplicates).
The plan action is the strongest of the group (`refused` > `parked` >
`install` > `skip` > `noop`), the outcome status the worst (`failed` >
`interrupted` > `deferred` > `parked` > `never-started` > `succeeded`, so
`remaining:` keeps any subject that did not fully succeed), `rc`/`dur` come
from the winning outcome row, and the reason is every row's reason joined in
row order (exact repeats dropped). The `--install-decide` stdout keeps full
per-finding granularity (it is the first rendering, §E.1). A plan whose rows
already explain a refusal (every candidate rejected before the seam — a
shrunken split set, a failed discovery) never synthesizes an `empty-list`
row: `empty-list` belongs to a genuinely empty candidate plan.

Continuation lines: `command:` (the restated invocation — `sudo gsa …` when
the run needed root, because §B.10's `-S`/`-B`/`-Sw`/`-Sy`/`-Su`/`-Syu`/`-U`
refuse to run as a plain user, and OMITTED when `remaining:` is empty: a
selection-less continuation cannot be pasted, §B.1; a STANDALONE run restates
the operator's own paths, never the staged ids a replay cannot resolve, and a
run that carried RANGES restates them after its targets — a range indexes the
listing, so replaying it against a narrowed `remaining:` would select a
different package), `remaining:` (space-
separated package IDs — every row not `succeeded`, in row order: failed,
parked, deferred, never-started, interrupted — a failed package must rebuild
before its consumers; the `-` placeholder subject of an empty-list plan is
never named, so the command stays pasteable, and an empty set renders an
empty value — the line is the same projection the outcome rows derive), `not-mirrored:` (argv-scoped: the run's OWN argv
spellings the restated command does not replay — a run that carried none
renders `-`), `env-required:` (ambient variables the resume must set). Continuation
arguments come from ONE flag-rule table with an explicit not-mirrored list;
`--dry-run`, `--leaf`, `--skip`, `--skip-built`, `--vcs-skip-tolerance`,
`--no-sync`, `--allow-broken-rustc`, `--fail-fast`, and the resolved
`--lanes`/`--jobs`/`--intensity` values are mirrored as explicit flags.
Automatic worker sizing mirrors `--jobs auto` so a resumed build can adapt;
prune strengths, one-shot actions (`-Q*`, `-Sy`, `-Ua`, `-M*`), and hidden
seams are never mirrored. **The update spellings are the exception:** `-Su`
and `-Syu` mirror as themselves (H9 — a `-Syu` continuation that downgraded
to `-Su` would silently drop the sync it recorded), so `-Su`/`-Syu` do
not belong in the never-mirrored list. Environment inputs are warned about (`env-required`),
never baked in. A replay re-applies the selection rules, including §C.3's
missing-prerequisite addition: a prerequisite the system still lacks joins
the replay (a build-only run never installs, so its resume can rebuild one),
while consumer expansion never grows the remaining set.

*Amendment (2026-10-14, cutover gap (b)/G4 — the flag-rule table as
implemented).* The mirrored set is exactly what
`crates/gsa-cli/src/record.rs` (`mirror_flags`/`NOT_MIRRORED`) replays, and
the resume fixtures pin that a dropped semantic flag is a bug. Mirrored:
`--dry-run`, `--leaf` (**true form only**), `--skip`, `--skip-built`,
`--vcs-skip-tolerance N`, `--no-sync`, `--allow-broken-rustc`, `--toolchain gcc|clang`, `--fail-fast`,
`--state-dir PATH`, `--build-dir PATH`, `--no-build-dir-prompt`,
`--config PATH`, `--no-register-ignorepkg`, `--aur-pin BASE=COMMIT`,
`--no-prefetch`, `--prefetch-ahead N` (non-default only), the `f` cluster
letter, and the resolved `--lanes`/`--jobs`/`--intensity` values. (The
`--build-dir` mirror is also what the prompt writes: an answered prompt's
continuation rebuilds into the same tree, while an accepted default mirrors
nothing. A `GSA_BUILD_DIR` that answered the question stays an
`env-required` entry, never a flag — the engine's own export of the chosen
root is excluded from that list.) Never
mirrored: the prune-strength `c` and `-Mc`/`-Mcc`/`-Mccc`; one-shot actions
(`-Q*`, `-Sy`, `-Su`, `-Syu`, `-Ua`, `-M*`) and their sub-flags (`--fix`, `--refresh-ownership`,
`--prune`, `--backfill`, `--tail`, `--keep`, `--show`, `--add`, `--remove`,
`--export-build-history`);
`--noconfirm`, `--quiet`, `--verbose`, `--machine`, `--color`; and every hidden seam (`--install-decide`,
`--lane-job`, `--build-history-user`, `--fetch-job`, `--stale-lock-check`, `--local-db-check`,
`--install-register`, `--register-ignorepkg`, `--qa-check`, `--check-recipe-catalog`, `--read-recipe-catalog`,
`--stage-recipe-catalog`). **`--leaf` is
mirrored only as the bare flag when true (gap G4): `--leaf=no`/`--leaf=yes`
are not spellings §B.8 defines and must never appear in `command:` — a
non-leaf continuation mirrors nothing and the absence IS the negation.**
`--state-dir`/`--config` are mirrored because a resume that loses the state
root or the IgnorePkg registration target changes behaviour — the previous
list here was incomplete, not the code excessive. `--toolchain` joins them for
the same reason (amendment 2026-11-11): it selects the compiler family AND
feeds the toolchain identity digest, so a continuation without it rebuilds
under the other family — and takes a surprise clean — while claiming to be the
same run.

*Amendment (2026-11-20, `--with` in the continuation).* `--with PKG`
(repeatable) is mirrored: a continuation that dropped it would rebuild a
provider whose one `pacman -U` no longer carries the stock consumer the move
was healed with (§E.3 2026-11-20 amendment), i.e. the run would re-enter the
refusal it recorded as solved. The roster above is therefore a list of
examples, not exhaustive — `crates/gsa-cli/src/record.rs` remains the
authority §L.1 names.

*Amendment (2026-10-28, H3 — argv-scoped `not-mirrored:`, vocabulary sync).*
The `not-mirrored:` line lists **only the run's own argv spellings** the
composed `command:` does not restate (`gsa-cli::record::not_mirrored_of`),
never the full not-mirrored roster; a run that carried none renders
`not-mirrored: -` (the empty marker). The roster above is updated to the
current vocabulary: one-shot actions now include `-Syu`, the retired
`-Ss`/`-Si`/`-Sg` spellings (2026-10-28, §B.4 amendment) are gone from every
vocabulary, and `--machine` is presentation-only and never mirrored.
`--dry-run` mirrors on the `-U` transaction record as well as plan records.
Pinned by `tests/gsa-model` rendering tests and the resume fixtures.

### H.3 Status vocabulary and reason keys

| Status | Lane code(s) | Reasons |
| --- | --- | --- |
| `succeeded` | 0 | `ok`, `skipped-current <evidence>`, `skip-built`, `freshness-waived`, `abi-provider-waived` |
| `failed` | 1, 125 | `build-failed`, `install-failed`, `lane-lost`, `log-unwritable` |
| `deferred` | 99 | `anchoring-refused`, `upstream-unverified`, `source-unfetchable` |
| `parked` | 98 | `waits-on-failed`, `waits-on-deferred` (and `coupled-batch` if the open decision resolves that way) || `never-started` | — | `dispatch-stopped`, `preflight-refused`, `interrupted-before-start`, `never-ready` |
| `interrupted` | 129, 130, 143 | `interrupted-mid-build` |

`blocked` (the `format: 1` name for `waits-on-deferred`) is superseded by
`parked`; deferral semantics themselves are unchanged (§I.3). A reason key
never claims more than the row means — a waiver row keeps its waiver reason,
not `ok`.

*Amendment (2026-10-14, cutover gap G3 — additive keys named).* §L.2 makes
reason keys open; this closes their opacity. Observed additions beyond the
table above (fixtures pin them): `mutex-timeout` (failed),
`install-failed <cause>` (failed — the install-time rows, e.g. an unopenable
pacman mutex; the row's last field is the specific cause),
`build-killed-by-signal-<n>` (failed — makepkg died of signal `n` other than
HUP/INT/TERM, which have their own lane codes), `lane-wait-failed` (failed —
the wait for makepkg never delivered an end state; the lane sends one TERM and
reaps, and the reason never claims a build failure),
`install-refused <cause>` (never-started — the
§E.3 refusal seen through the outcome rendering), `dry-run` (never-started),
`held-after-install-failed` (never-started — a staged wave group after an
earlier group failed), `startup-refused` (never-started — the run was refused
before any lane started), `park-marker-unwritable` (failed — the lane settled
`lost 125` because its park marker could not be written), `log-unwritable`
and `interrupted-mid-build` as listed. Any new key lands here in the same
change. *Correction (2026-10-28, T6 — signal identity is not a reason key).*
This amendment previously listed `signal-term`/`signal-hup`/`signal-int`;
no engine surface emits them and the fixtures pin `interrupted-mid-build`
for every signal-ended lane, exactly as §I.3 states ("what started is
`interrupted interrupted-mid-build`"). The signal that ended the lane rides
the lane code (129/130/143, §F.1), never the reason key. (T9: `startup-refused`
and `park-marker-unwritable` added to this list in the same pass — they were
fixture-pinned keys missing from the recorded vocabulary.)

*Amendment (2026-11-15, the mirror gate — `mirror-unusable`).* One additive
`failed 1` key: `mirror-unusable <source name> <mirror path>`. It names a
SOURCE-CACHE fact, not a recipe fault and not a build attempt — the lane
refuses before spawning makepkg (§B.5), so nothing compiled and its
`build-failed` would be a false claim. The reason carries the
`gsa-recipe::sync::SnapshotRefusal` keyword of the same name (§B.4), so one
word means one fault on both paths. Pinned by `tests/anchor-defer.sh`.

*Amendment (2026-11-15, fetch-only rows — `disk-floor` is a deferral).* A
fetch-only (`-Sw`) record maps its verdicts as `ok` → `succeeded`,
`failed` → `failed`, and `skipped` → `succeeded` **only for a routine skip**
(`vcs-only`, `not-a-candidate`: nothing was to be fetched, so `remaining:`
must never re-fetch it). A skip the run imposed — `disk-floor` — is
`deferred disk-floor` with `rc`/`dur` `-`: the fetch never started, so a
`succeeded` would claim an action the disk prevented and would hide the
package from `remaining:`. It is the only `deferred` row that carries no lane
code, because a paused fetch spawns no lane (R2-juno-6: `tcl succeeded - -
disk-floor` was the record calling a skipped fetch a completed one).

*Amendment (2026-11-15, host prerequisites — R2-maya-2).* Two additive keys,
both naming a HOST fact so neither claims a recipe failure (nothing compiled on
either path):

- `host-prerequisite-missing` — `never-started` when the pre-dispatch gate
  refuses the run (every row; the prose names the program, the package that
  provides it, and under a privileged run sudo's `secure_path` mechanism,
  §G.1), and `failed 1` when makepkg's own `check_software` still refuses a
  lane with `E_MISSING_MAKEPKG_DEPS` (15) — the package log then carries
  makepkg's `Cannot find the <tool> binary.` A lane that could not start is
  not `build-failed`.
- `dependency-install-failed` — `failed 1` for makepkg's
  `E_INSTALL_DEPS_FAILED` (8): a declared dependency the configured mirrors
  could not resolve or install.

The gate probes the PATH a lane inherits (the build-user drop preserves it)
for the binaries `executable_*` requires unconditionally — `fakeroot` — so an
optional degradation (`ccache`, `distcc`, a VCS client a recipe does not use)
is never a refusal. Pinned by `tests/host-prerequisite.sh` (both seams
falsified red-first) and `gsa-build`'s exit-classification unit test.

### H.4 Annotated example

```
--- run record begin ---
format: 2
selection-source: sets=@git leaf=no range=-
order: glib2-git gtk4-git gimp-git niri-spicy-git
lanes: 2
normal-jobs: 6
core-jobs: 4
intensity: xhigh
toolchain: gcc                     <- the family the selection resolved to
toolchain-identity: gcc|gcc (GCC) 15.2.1 20250617|9f2c…  <- §B.11 identity
started: 1794412800                <- run began
ended: 1794414600                  <- record closed
outcome: failed                    <- run-level outcome, from the rows below
rc: 4                              <- cone-stop run with a failure (§G.1)
--- plan ---
glib2-git build-install ok         <- planned action before dispatch
gtk4-git build-install ok
gimp-git build-install ok
niri-spicy-git build-install ok
--- outcome ---
glib2-git failed 1 812 build-failed        <- the failure
gtk4-git parked - - waits-on-failed        <- consumer cone parked (§I.1)
gimp-git parked - - waits-on-failed        <- cone reaches it through gtk4-git
niri-spicy-git succeeded 0 1450 ok         <- unrelated work ran to completion
--- continuation ---
command: sudo gsa -S glib2-git gtk4-git gimp-git   <- privileged run; omitted when remaining: is empty
remaining: glib2-git gtk4-git gimp-git
not-mirrored: -
env-required: GSA_STATE_DIR
--- run record end ---
```

`rc` and `dur` are integers (seconds) or `-` when the package never produced
one. The reason is the remainder of the line.

---

## I. Failure policy

### I.1 Cone-stop is the default everywhere

A failed package **parks its dependent cone**: the transitive closure of its
consumers over build-order edges, computed from the topology at run start.
Parked packages are not dispatched, get explicit run-record rows
(`parked waits-on-failed`), and land in the continuation's `remaining` list.
Dispatch continues with every package outside the failed package's cone. The
run exits non-zero (§G.1: code 4).

### I.2 What happens to lanes already running

In-flight lanes are NEVER killed by a failure. They drain; their builds and
installs complete and their outcome rows stand. Only dispatch of not-yet-started
cone members is suppressed. A lane child that was spawned but had not started
its build when the park landed writes `parked 98` (§F.1).

### I.3 `--fail-fast`, deferral, and interrupt

- **`--fail-fast`** restores the old contract: the first failure stops new
  dispatch, in-flight lanes drain, unstarted packages become
  `never-started dispatch-stopped`, and the run exits 1.
- **Deferral keeps its existing semantics and is independent of both modes**: a
  rc-99 lane (`anchoring-refused`, `upstream-unverified`,
  `source-unfetchable`) parks only its own dependents
  (`parked waits-on-deferred`), dispatch continues with unrelated work in
  `--fail-fast` runs too, and the run exits non-zero (5 when it is the only
  blemish). A deferral never licenses a skip and never fails the run.
- **Interrupt**: one signal → §K.3 teardown → exit **130** with the full run
  record (plan, outcomes, continuation) exactly as a completed run prints.
  What started is `interrupted interrupted-mid-build`; what never launched is
  `never-started interrupted-before-start`.

### I.4 Loud reporting (the fail-fast mitigation)

Today's documentation calls fail-fast load-bearing: it stopped the 2026-09-06
rust-git-against-minimal-llvm-git class from compounding
(`AGENTS.md` rule 11 context; `docs/plans/plan-gentoo-qol.md` M4/Q2). The owner chose
cone-stop as the default anyway; the mitigation is **loud reporting plus the
escape flag**, and both are normative here:

1. the prose summary names every failed package with its log path, the full
   parked cone with each member's park reason and the failure that parked it,
   and every deferred package with its reason;
2. the machine block carries the same rows (`parked` is a status, not prose);
3. the exit code is distinct and non-zero (4), so an unattended script cannot
   mistake a continued run for a clean one;
4. `--fail-fast` exists, is documented in `gsa --help`, is mirrored in
   continuations, and is fixture-covered.

---

## J. State layout

### J.1 `/var/lib/gsa` (the state root)

| Path | Content |
| --- | --- |
| `/var/lib/gsa/index/` | the binpkg index (J.4) |
| `/var/lib/gsa/standalone/` | standalone-target staging work areas (§B.11, §C.1): one staged one-node workspace per run, rewritten wholesale |
| `/var/lib/gsa/abi/` | ABI token records and subscription records (`consumer\|version\|provider\|token`), the installed-ELF view `-Qr` reads (live, on demand — F3, 2026-10-28), preserved-lib registry (Phase 4 — nothing writes it yet) |
| `/var/lib/gsa/world`, `/var/lib/gsa/sets/` | the world file and user sets (`config/sets/` remains the committed source; the state root holds the runtime copy) |
| `/var/lib/gsa/runs/` | run history: one recorded run record per run (the `format: 2` struct), its continuation, and the bounded retention bookkeeping |
| `/var/lib/gsa/logs/` | per-package build logs (today `.state/logs/`): `logs/<pkg>.log` is the live log, rotated once to `.log.1` at lane start, so the live file is bounded by one run |
| `/var/lib/gsa/locks/` | the pacman mutex and run lock |
| `/var/lib/gsa/toolchains/` | per-recipe toolchain identity records (GCC-identity invalidation, `docs/design/architecture.md` §3) |
| `/var/lib/gsa/abi-repair/` | forced-rebuild markers for in-run ABI repair (rule 25(d)) |

Logs live under the state root, not `/var/log/gsa`: one root means one
ownership rule (§J.5), one override, and one prune story; these are per-run
engine artifacts, not syslog material.

*Amendment (2026-12-16, retire store refresh).* The state root contains
neither a checkout nor a refresh stamp for a checkout. Historical records remain readable.
*Amendment (2026-10-23, lane-state markers).* Two run-scoped observability
files join the state layout — they make "is it stuck?" answerable without the
event stream:

| Path | Content |
| --- | --- |
| `/var/lib/gsa/runs/current` | a pointer file naming the live run id (atomically replaced at run start; keeps naming the last run after it ends) |
| `/var/lib/gsa/runs/<run-id>/<pkg>.started` | one line `pid=<pid> epoch=<secs> log-offset=<bytes>` per spawned lane — the log offset is sampled BEFORE the spawn; the lane log is rotated at lane start, so the offset is normally `0` and only retains meaning when the rotation was refused |
| `/var/lib/gsa/runs/<run-id>/run.open` | one line `pid=<supervisor pid> epoch=<secs>`, written at run start: the run's own liveness stamp |
| `/var/lib/gsa/runs/<run-id>/run.closed` | one line `epoch=<secs>`, written only when the run reached its record |
| `/var/lib/gsa/runs/<run-id>/run.died` | one line `epoch=<secs>`, stamped by the orphan sweep on a run that has `run.open` but no `run.closed` |

Observability, never behaviour: a marker/pointer write failure is a loud
`note` event and never stops a run (unlike §F.1's fail-closed park markers).
The startup orphan sweep reaps a dead run's `.started` files with its `.result`
/`.park` files — EXCEPT for a run that died before it could persist its
record (`run.open` without `run.closed`): that run's markers are evidence, so
they survive and `run.died` dates the death. `gsa -Mh` lists such a run after
the recorded ones as `in-progress` (its `run.open` pid is alive) or `died`,
and `gsa -Mh --prune` retires the directory — a live run is never touched
(blind-review finding, 2026-11-11: the history alone could not answer "was a
run in flight when I lost the terminal?", and the next sweep destroyed the
answer). Pinned by `supervisor::tests::
lane_state_markers_and_the_view_tick_land_during_a_run`,
`lock::tests::a_died_run_keeps_its_markers_and_a_finished_one_is_swept` and
`tests/gsa-maint-v2.sh`; consumed by the dashboard tails
(`tests/dashboard-pty.sh` section A).

*Amendment (2026-11-11, log rotation + run-history retention).* Two
bounded-retention tightenings, both state truth:

- **One lane-log generation.** The supervisor renames `logs/<pkg>.log` to
  `logs/<pkg>.log.1` (replacing any previous `.1`) immediately before a lane
  spawns, and samples the log offset afterwards. The live log therefore holds
  the current run only, and `-Ml --keep` can actually shrink the store (a
  single append-only file could not be pruned by count). A refused rotation
  is a loud warning and never a gate: the lane's own append open still
  decides whether it can log.

- **One resume pointer per selection.** `gsa -Mh --prune` keeps the newest
  unfinished record for each `selection-source`; older unfinished records for
  the same selection are superseded (the newer record already names every
  package that still needs work) and prune with
  `superseded-resume-pointer remaining-<n>`. A chronic failure can no longer
  grow the history without bound.

Pinned by `tests/log-ownership.sh`, `tests/run-record.sh` and the
`gsa-maint` history tests.

### J.2 What stays with the build user (W4's relocation)

makepkg's working state lands in the **build user's cache**, never beside the
recipe: the engine passes `BUILDDIR` (build trees), `PKGDIR` (staging) and
`PKGDEST` (finished `.pkg.tar.zst` archives) at `--build-dir PATH` /
`$GSA_BUILD_DIR` / config `build_dir` / `<build-user-home>/.cache/gsa`
(`build/`, `pkg/`, `pkgs/` below it), creating and handing those dirs to the
build user (§B.10). A build-shaped run asks for the root on a TTY unless one
of those tiers (or `--no-build-dir-prompt`) already answered it (§B.8
amendment 2026-11-08).
`SRCDEST` is the engine's too since the config rework (§B.11): the `srcdest`
gsa.conf key, built-in `~/.gsa-src`, with no environment rung and no
makepkg.conf rung — a build that fetched into one cache can never compile from
another. The binpkg index refers
to the archives by hash wherever they live; archive discovery scans the shared
`PKGDEST` plus the recipe dir (pre-W4 trees) and matches every candidate by
`.PKGINFO`/output-name truth, so a shared `PKGDEST` can never hand over
another recipe's archive. Per-archive VCS revision baselines stay with their
archives.

*Amendment (2026-12-16, recipe source ownership).* A development workspace
remains under developer control. The engine never moves or takes ownership of
a checkout. Use the external migration utility to inventory and retire old stores.
A catalog run resolves the manifest and stages only the selected recipes and
required dependencies. A worker stage uses a private `workers = true` marker
and a record under `config/workers/<id>` for each lane. These records carry
no edges and cannot serve as a workspace for a new selection.
*Amendment (2026-12-20, build identity and drift cleanup, rule 6, §§B.11,
D.1, G.1, H.3).* The canonical marker and `--build-identity` hash the
makepkg composite without its engine-generated `PACKAGER` assignment.
Site configuration bytes and appended flags remain inputs. The engine also
accepts an existing marker that exactly matches the same current identity
with the generated assignment included. It writes the canonical marker
after a successful build and VCS baseline recording.

Before dispatch, a cache tree still in use defers that recipe with
`toolchain-cache-busy` (rc 5 when the run has only deferrals), naming the
path and PID. Failure to inspect or remove required cleanup targets refuses
the run with `toolchain-cleanup` (rc 3), naming the error and path.
Both leave the drift marker in place for the next attempt. The upstream
verification before drift cleanup under `--skip` still precedes deletion.
An older complete archive that survives version-scoped cleanup cannot be
claimed by `--skip-built` after drift.
Conflicting static PKGBUILD and published `.SRCINFO` package bases must be
reconciled before cleanup can select a shared cache tree.
The run-record grammar and format version are unchanged.

### J.3 State-dir override (first-class)

`--state-dir PATH` beats `GSA_STATE_DIR` beats the `gsa.conf` layers'
`state_dir` (§B.11) beats the built-in `/var/lib/gsa` — fixtures use a
`$TMPDIR` workspace, unprivileged runs may use a user-writable path. When the
resolved root is unwritable and no override is given, the run fails early,
naming `--state-dir` as the remedy. There is never a silent fallback to a home
or workspace-local directory: a split state root is the failure mode §J.5
exists to prevent. `--build-dir PATH` (or `GSA_BUILD_DIR`, or config
`build_dir`, §J.2) is the matching override for the build cache — the two roots are relocated
separately and never silently merged. A state override cannot select a recipe source.

### J.4 The binpkg index (hash-bound, manifest-v2 style)

One row per retained built instance:

```
pkgbase|pkgname,…|full-version(epoch:pkgver-pkgrel)|archive-filename|sha256|size|abi-token|provides|vcs-baseline|built-at
```

`sha256` and `size` are computed from the archive bytes at index-write time;
the row is written only after both are known (fail closed on divergence). An
archive whose bytes disagree with its row is index-invalid: it never installs,
and `-Md` reports/repairs it. When a same-path rebuild leaves several rows
naming one archive file, the **newest registration (highest instance) binds
the bytes** — a stale row never fails a rebuilt archive (2026-10-28, §J.4 gate
conformance; `gsa-state::index::find_archive` exact-path branch). A filename
fallback with several same-named candidates still refuses to guess. `-s`
currency, install discovery, and provenance
read the index instead of re-deriving filenames. The ABI token is **derived**:
`hash(sorted bare-soname provide set actually shipped)` (bare stems only —
`libfoo.so`, never the auto-versioned form; `AGENTS.md` rules 25(a) and
30), with an optional declared `abi-rev=<n>` topology tag as an override for
ABI moves derivation cannot see (LLVM C++ ABI snapshots, Qt private API —
`AGENTS.md` rules 5 and 13). The token is recorded in the index row at
build time and in the installed-ABI record at install time. **Signed indexes
are deferred** (owner decision); the index is tamper-evident only through
content hashes.

*Amendment (2026-11-14, a damaged JSONL store is a refusal that names its
repair).* The three append-only stores (`index/binpkg.jsonl`,
`runs/history.jsonl`, `kv/kv.jsonl`) share one reader
(`gsa_state::store::read_json`). A line that does not parse is **reported,
never folded as fact**: the surviving rows are not the whole truth, so the
reader refuses (rule 71) rather than answering from a prefix — the reader
hands back the offenders and each surface renders them as `corrupt-row <store>
<name> line <n>: <detail>`. One refusal, `CorruptLine::refusal`, is the only
wording.

An **unterminated final line** is the one damage the engine can locate
exactly: it never formed a row, so the bytes before it are the complete
prefix. For that case alone the refusal names the repair —
`truncate -s <keep-bytes> <path>` — because every verb builds the same context
first, so a refusal that named no remedy left the store unrepairable *by the
engine's own verbs* (round-3 audit, STD-R3-02). The engine **applies
nothing**: a store deliberately cut with `truncate -s 70%` is textually
identical to a torn tail, so the repair stays a human decision, and an
interior corrupt row (a complete line that does not parse) offers no
truncation at all — that would delete good rows. Applying the named offset
loses no row and the store reads clean afterwards.

*Amendment (2026-11-15, the DIAGNOSIS owns the class too — R2-vera-3).* A
corrupt row was visible only from the surfaces that GATE on their store: `-Q`
and `-Qb` refused over a torn index row while `gsa -Md` — the verb whose job is
reconciling runtime state — reported `doctor report N finding(s)` listing other
defects, with the corrupt row in neither the diagnosis nor its `--fix` plan.
The doctor now owns the class for all three stores: `Findings::corrupt_rows`
gathers `BinpkgIndex::corrupt`, `RunHistory::read`'s and `Kv::list`'s
offenders, and they render as `corrupt-row` findings (`<store>:<line>` subject,
the detail in the reason) that COUNT as findings, so `doctor clean` can no
longer be printed over a store nothing can read.

`--fix` names the class and still applies nothing: a corrupt row renders as a
`keep` row — `corrupt-row — human repair, <remedy>` — so the one verb that
repairs hands the operator the same `truncate -s <offset>` the refusal names,
while the engine itself never truncates (STD-R3-02 above). The remedy text is
ONE derivation, `CorruptLine::remedy`, read by both `CorruptLine::refusal` and
the doctor, so a remedy cannot appear in the refusal and go missing from the
diagnosis. Likewise `CorruptLine::detail_line` composes both the `corrupt-row`
family rows and `render`, so the family word is never doubled
(`corrupt-row corrupt-row …`).

The same arm closes the rule-71 gap beside it: an UNREADABLE side-car file
(the run history, the kv store) used to be read with its error dropped — the
index arm named its own read failure while its two siblings answered "no
records" — so `Findings::store_errors` reports it as `<store> failed <message>`
and it counts. Only the INDEX refuses the repair (`--fix` would tombstone or
reindex against a fiction); an unreadable run history or kv store is a finding
the diagnosis owns and no repair touches.

Pinned by `gsa-maint`'s
`doctor_and_audit::doctor_names_a_corrupt_store_row_and_never_applies_its_repair`
and `doctor_and_audit::doctor_names_an_unreadable_side_car_store_instead_of_reading_it_as_empty`,
and `tests/gsa-maint-v2.sh` §b.

### J.5 Write-time ownership (rule 19)

Every state file is owned by the **privileged runner** from the moment it is
created: mutating runs are root (§B.10), so engine state (`index/`, `runs/`,
`logs/`, `locks/`, `kv/`) is root-owned and `run.lock` root-owned is correct
state, not corruption (docs/plans/plan-gsa-isolation.md). The gate covers the state root
ONLY. Development workspaces remain outside it. The write-time gate quarantines
any file owned by someone the running engine is not as
`<path>.stale.<epoch>.<pid>` (preserved, announced — never a silent adoption)
before the write opens it, or fails naming the remedy (`--state-dir`). The
pacman mutex inode is the exception that proves the rule: a transaction flocks
it in place (`sudo -n flock -x -w 600`, `crates/gsa-build/src/shim.rs`) and a
possibly-held lock inode is never renamed. Any new state-write site must pass
the ownership gate before opening.

*Amendment (2026-10-17, fd-based gate).* The gate opens the target with
`O_NOFOLLOW` and checks the fstat of the very fd the write uses (one seam,
`gsa-sched::lock`; the `gsa-state` gate is a thin wrapper), closing the
symlink-follow and check-then-use races on the final path component. Residual
(scope, not oversight): parent path components still trust the runner-owned
state root.

---

## K. Concurrency and process contract

### K.1 Lanes

A lane is an isolated child process group per package that **exec's** the
makepkg supervisor — no interpreter per lane. Build-side commands are dropped
to the build user (§B.10); `makepkg` never runs as root. The engine exports
the lane's job count as `GSA_BUILD_JOBS` and rewrites `MAKEFLAGS`/`NINJAFLAGS`
(stripping their `-jN`, preserving the caller's other flags). Because makepkg
sources its config AFTER the environment and preserves only
`PKGDEST`/`SRCDEST`/… from env, the rewrite alone could never beat a
config-file `MAKEFLAGS="-j$(nproc)"` (2026-11-01 wall: llvm-git ran
`ninja -j24` against `core-jobs: 7`) — every makepkg spawn therefore also
gets `--config <build-cache>/lane-makepkg-<family>.conf`, the generated
composite of §B.11: the built-in universal and per-compiler bodies, the site
files (baseline then the build user's clone), then the engine-owned paths and
the lane's job flags from `GSA_LANE_*`. It does NOT replicate makepkg's own
layering — `/etc/makepkg.conf`, its drop-ins and `~/.makepkg.conf` are never
sourced (amendment 2026-11-01, superseded 2026-11-10 by the config rework).
Every makepkg spawn additionally carries `BUILDDIR`/`PKGDIR`/`PKGDEST`/
`SRCDEST` for the build-user cache (§J.2) and `GIT_CONFIG_COUNT=0`; the
`PACMAN` shim keeps makepkg's own dependency installs on the transaction lock
(§K.3). `makepkg --verifysource` (the fetch engine, §D.1) is handed the same
composite, so a fetch and its build share one source cache. Per-package logs are
written under the state root through the ownership gate (§J.5).

### K.2 Scheduling invariants (kept)

Selection is mandatory; build order is meaningful; under `-S` each package is
installed before its consumers compile; `core` members run alone; the
`build-tools` band dispatches its members before other ready packages while
respecting build-order edges. Resource budgets are host-derived. The run
prints its baseline and each lane’s worker count.
A deferral parks one recipe and never stops dispatch; a failure parks a cone (§I).

*Amendment (2026-11-25).* Intensity scales detected CPU threads and memory
after the configured reserve: `low` 35%, `medium` 75% (default), `high` 95%,
and `xhigh` 110%. All four levels share one automatic lane policy (up to four
lanes, sized at four scaled threads and four scaled GiB per lane). See
[portability](portability.md) for rounding, job budgets and overrides. The
retired `max` value is rejected for new invocations. Historical format-2
records remain readable. Select a supported level before replaying a saved
continuation that carries `--intensity max`.

*Amendment (2026-11-25, adaptive workers).* Dispatch reserves one CPU slot
and estimated memory per worker across active lanes. It admits ready lanes
in existing dispatch order and reserves one worker per admitted lane before
sharing extra workers. Core still runs alone and uses the core memory
baseline when package-specific history is unavailable. An idle scheduler may
start its first ready lane with one worker when the estimate exceeds the
budget. Explicit normal-job limits still apply. Format-2 job scalars
describe the baseline. Lane-start reports the assigned count. History is advisory,
snapshotted at run start, and separate from run records and privileged
state. Successful measured lanes merge their usage into build-user history. When an accounting scope remains populated after its lane exits, the scheduler attempts to terminate its remaining processes and discards the sample. Cleanup failures are reported and stop further dispatch.
See [portability](portability.md) for measurement, precedence and fallback.

### K.3 Transactions and signals

- During a human terminal build/install run, the dashboard clears its live
  frame immediately before the post-build `pacman -U` is spawned. Pacman writes
  to terminal stdout directly and its stderr is forwarded live, with lock
  removal advice suppressed. The next supervisor event draws below the
  transaction output. Machine runs and redirected stdout retain captured
  transaction output and the existing event grammar.

- **One `pacman -U` at a time**, serialized by the state-root mutex; makepkg's
  own dependency installs are routed through the same lock (the `PACMAN` shim).
  A system `db.lck` is NEVER deleted automatically; lock idleness is proven by
  an open-file-descriptor scan, not by filenames.
  *Amendment (2026-11-15, `I1-sol-4` — the shim carries the configuration).*
  The `PACMAN` shim is the ONLY choke point for makepkg's own database reads:
  `/usr/bin/makepkg` resolves `PACMAN_PATH` from `$PACMAN` and routes every
  `run_pacman` call through it, so the shim must carry the run's `--config`
  (absolutized, §K.1's recipe cwd) as a fixed `--config <path>` argv pair on
  BOTH paths — the read-only branch (`-T`, `-Q*`) and the transaction branch
  (`-S --asdeps`). Without it the dependency test and the missing-dependency
  install judge the HOST database while the engine's gates judge the named
  one, so a dependency installed in `--config`'s DB reads as missing and a
  satisfiable build is refused (`error: target not found`). A run that names
  no configuration bakes no pair (the host IS the target). The shim's
  idempotency compares the generated BODY, never the file's size: a run that
  names a different `--config` must not keep reading a previous run's
  database through a shim left behind.
  *Amendment (2026-10-28, H10):* the state-root mutex is
  `<state>/locks/run.lock`. A build-user-only verb (§B.7 `-Mm`) cannot open a
  root-owned state root's lock and must not run under a root supervisor; when
  — and only when — the state lock fails with EACCES/EPERM (never on
  contention, which stays a `run-in-flight` refusal) the run holds a fallback
  lock at the build cache root (`build_root`/`run.lock`) instead. The fallback
  serializes build-user maintain runs among themselves but does NOT mutually
  exclude root engine runs over the same state root — a permission split
  cannot provide one mutex.
  *Amendment (2026-11-15, the held-lock refusal).* A busy run lock refuses
  rc 3 `startup-refused` and the refusal STATES three things, never implying
  them: the lock path; whether the holder is a live `gsa` run — decided from
  the `/proc/*/fd` scan for the lock's inode (`holder pid N is a live gsa
  run` / `holder pid N is not a gsa run`), falling back to the pid the file
  records when no process has it open; and the exact command that clears a
  genuinely stale lock (`rm <path>`). A live holder's remedy is to let that
  run finish, never to delete its lock. The acquiring writer truncates the
  file before recording its pid, so a longer stale pid cannot survive the
  overwrite. `-Md` reports the same state from the same derivation, and
  `--stale-lock-check` adds `run-lock:`/`run-status:`/`run-holder:` rows
  after its unchanged `db.lck` rows (R2-vera-8: the only lock verb answered
  `db.lck status: free` while a run was refused for this lock).
- **`sudo -n` only.** The engine never prompts for CREDENTIALS (a TTY changes
  nothing). The one question it may ask is §B.7's destroyed-set consent, and
  only on a terminal; every non-interactive caller gets the refusal instead.
  The preflight refuses to start an install run whose installs cannot
  succeed; a credential lost mid-run stops dispatch exactly once, drains
  in-flight lanes, and exits non-zero.
- **Signals**: the first signal sends ONE `SIGTERM` to each child process
  group, starts a shared grace window, then `SIGKILL`s survivors. A second
  signal escalates immediately (kill children now, no further grace). The run
  then reports the outcome, persists the run record (§H) and exits 130. SIGHUP/SIGTERM/SIGINT
  receipt by a child is reported through the lane codes 129/143/130.
  *Amendment (2026-10-14, gap G5 closed by documentation):* the grace window
  is 30 s (`gsa-sched::signals::STOP_GRACE_DEFAULT_S`) and its knob is
  `_GSA_STOP_GRACE_S` — deliberately **not** in the §B.8 roster: an
  unadvertised fixture override (the fish `_LANE_STOP_GRACE_S` seam carried
  over unchanged), unparsable values falling back to the default.

  *Amendment (2026-11-08, the unadvertised-override class).* The `_GSA_`
  prefix IS the convention, and every member of the class is named here so a
  reader can tell a fixture knob from an operator knob: `_GSA_STOP_GRACE_S`
  (above), `_GSA_FETCH_RETRY_S` and `_GSA_DISK_FLOOR_GIB` (`gsa-fetch`), and
  `_GSA_TEST_PROBE_ROOT` (`gsa-install`'s local-DB liveness probe). A
  `GSA_`-prefixed name is an operator input and belongs in the §B.8 roster;
  a fixture-only knob that needs to act on a production path therefore
  carries `_GSA_`, never `GSA_` (the 2026-11-08 rename).
- **Orphan sweeps**: startup and post-run sweeps reap `--lane-job` /
  `--fetch-job` processes from earlier runs whose result files are unowned,
  and stale run artifacts (`.tmp.*`, abandoned result files). Unrelated
  `makepkg` processes are never touched.

---

## L. Change-control rules

1. **Every new flag lands in three places in the same change**: `gsa --help`
   (the authoritative roster), the continuation flag-rule table (as `mirrored`
   or `not-mirrored`, explicitly), and at least one fixture. A flag absent from
   the table is a bug; a flag absent from `--help` does not exist.
2. **Row/record grammar changes bump the format number** (`format: 2` → `3`),
   land with the parser fixture updated in the same change, and are listed in
   this document. Additive scalars and additive reason keys do not bump.
3. **Fixture expectations are derived from records, never from pinned counts**
   (`AGENTS.md` rule 25(j)): sizes, cone membership, order, and remaining
   sets are computed from the topology and the run record the run produced.
4. **Every check is falsified red-first**: before trusting a new check, break
   one input in a scratch copy and watch it fail naming what broke. A check
   that cannot fail is deleted, not kept green.
5. **Fixture conventions hold**: non-mutating, `$TMPDIR`-scoped, parallel-safe,
   stub-driven through `GSA_FAKE_*` (§D.2), sibling scenarios as `( subshell )`
   sections in one file per subject, expectations asserted on the machine
   record (prose is pinned in exactly one rendering test).
6. **Behavioural changes to scheduling, install, state, or signals require a
   fixture in the same change** — there is no CI and no compiled test surface
   beyond fixtures and `makepkg`; a real rebuild is never a syntax check.
7. **`AGENTS.md` moves with the contract**: an operational contract change
   updates the matching AGENTS.md rule. This document's amendment to ADR 0003
   (run-record persistence, §H.1) is recorded here and in the maintainer's
   private warehouse, where the ADRs now live (2026-11-18 amendment).
8. **Verification is never weakened to get green** (`AGENTS.md` rule 15;
   §A.3.4): no `--skipchecksums`, no `--skippgpcheck`, no dropped `#signed`, in
   any code path including hidden seams and future phases.
9. **Two vocabularies, one meaning** (owner decision 2026-10-23): the human
   default is readable prose — a TTY run renders the live progress box
   (progress header, per-lane rows with run-scoped log tails, spinner +
   last-event footer), a pipe renders append-only event lines plus the 10 s
   `STATUS:` hint; the machine vocabulary is the leveled `LEVEL event k=v`
   grammar (`output::kv_line`: one line per event, space-free values,
   `action=` names the next move) and is what a captured stdout gets by
   default, or `--machine` selects explicitly (2026-10-28, H2: `--human` is
   retired — presentation follows the terminal and never changes hands).
   Every event renders in BOTH vocabularies and the machine grammar is
   unit-pinned (`render::tests`), the box is fixture-pinned
   (`tests/dashboard-pty.sh`), and the colour ladder, the `-Q` table
   geometry, the width fitting and the footer alignment are pinned by
   `tests/rendering.sh` (the only fixture allowed to assert on rendering
   geometry; prose WORDING stays pinned in `tests/dashboard.sh` alone). A wording change breaks exactly those pins,
   never the record grammar (§H/§L.2). **Colour belongs to the human
   vocabulary only** (2026-11-11): one seam (`gsa-cli::style`) owns the
   roles and the `--color`/`NO_COLOR` ladder, the machine channel never
   carries an escape, width is measured in VISIBLE columns (so a coloured
   row still fits `width - 1`), and no state is ever signalled by colour
   alone. A narrow terminal refits rather than crops (2026-11-11, F1):
   `-Qi`'s label cell is 18 columns at a comfortable width and shrinks to
   half the terminal (floor 8) so a value keeps the label's line, and the
   dashboard re-probes the width on every redraw, so a resize is followed. `tests/rendering.sh` pins all four. **The one exception to
   "presentation follows the terminal"**: `--color=always` is an explicit
   request for the human rendering, so it crosses a pipe too (the machine
   vocabulary has no colour to ask for); `--machine` still wins. `-Qb`
   stays the verbatim wire row and is never styled. **Event formatting and table presentation**.
   `--machine` selects the structured event grammar for command paths that
   emit events (`-S`/`-B`/`-U`/`-M` runs). For queries with human tables it
   selects the stable flat rows, even with `--color=always`. Row-only
   listings keep their stdout format.

   **Human message markers** (2026-12-21). Engine phase messages use
   `::`, input prompts use `==>`, and informational notes and recovery
   hints use `-->`. Explicit warnings use bold yellow `warning:` and
   errors use bold red `error:`. The markers and severity words are
   present without color. Routine rows keep their plain layout and
   status reports retain their meaningful status words and glyphs.
   `gsa-cli::output` selects the markers and `gsa-cli::style` owns the
   palette. Child tool streams, machine events, data rows and run records
   retain their own formats. Prompt rendering leaves consent and
   interactivity rules (§B.7–8) in effect.
10. **Smoke tests run the INSTALLED engine** (owner decision 2026-10-23):
   "it works" means the packaged `gsa` binary behaves. Every smoke check and
   the fixture battery (`tests/run-all.sh`) default to `command -v gsa` and
   name the binary they exercised; a nested crate build (`target/*/gsa`, a
   per-fixture `--target-dir` tree) is NEVER the smoke subject.
   `GSA_TEST_GSA_BIN` is the explicit pre-install override and a recorded
   deviation. The deploy loop therefore ends: ship → install (`sudo gsa -Sy`
   + `sudo gsa -S gsa-pm`) → validate what was installed. (Violated once:
   green battery against `target/debug/gsa` while the installed r418 engine
   shipped old behaviour — the gap that produced this rule.)

*Recorded deviations (2026-10-23, UX wave).* (a) the dashboard width is
probed once per run (`tput cols` → `COLUMNS` → 80, floored at 20) — a mid-run
terminal resize refits on the next run; (b) the install transaction's
interrupt lines (`install.rs`: `signal <sig>` / `teardown …`) deliberately
stay prose in BOTH vocabularies — they ride the transaction surface, not the
event catalog, until that surface splits.

*Recorded changes (2026-10-28, interface-consistency wave).* (a) H1: `gsa
--help` regrouped — families and command surfaces in family order (`-Q`,
`-S`, `-B`, `-U`, `-M`); (b) H4 was superseded by the database refresh
amendment of 2026-12-16. (c) H3/H6:
the human surface speaks per-action prose (fetch verdicts `gsa-fetch: …`, the
exit summary de-duplicates scalars the record already answers) while the
`format: 2` rows stay byte-stable; (d) H5: the group roster is discoverable
(`gsa -Qg`, `gsa -Ms`); (e) I5: `@name` user-set resolution is the
kv-store/`config/sets` union (§C.2). Fixture pins: `tests/gsa-sync-v2.sh`,
`tests/gsa-fetch-v2.sh`, `tests/gsa-maint-v2.sh`, `tests/run-record.sh`, and
`gsa-cli::help`/`gsa-cli::render` unit tests.

---

## Open decisions for the owner

1. **Cone-stop inside a coupled batch.** §I.1 parks exactly the failed
   package's transitive consumer cone, per the owner decision. Should members
   of the same `abi=must`/`abi=should` coupled batch also be parked (reason
   `coupled-batch`) when one member fails, even if they are not consumers?
   — **Recommendation: yes, park them** (reason `coupled-batch`): a half-moved
   ABI wave is precisely the bricking class `AGENTS.md` rules 13/23
   guard against, and the batch is defined to move as one pass.
2. **Binpkg retention budget.** §J.4 says "retained instance" without a number.
   — **Recommendation: N=2 instances for provider/hub recipes (`core`
   membership or ≥2 consumers), N=1 elsewhere**, citing the 38 GB texlive
   landmine (the recipe repository's `AGENTS.md`, "Landmines / one-offs") and
   the rollback use in ABI waves; `gsa -Mh`-style `--prune` and `gsa -Md`
   enforce it.
3. **World seeding at cutover.** The world file needs an initial content when
   the side-car DB is created. — **Recommendation: seed world with every recipe
   in `git`, `stable`, `core`, `misc`, `build-tools`, and leave `app` members
   out unless explicitly added** (`app` is documented as optional
   applications); one `gsa -Mw --add` pass can change it.
4. **`format: 2` adoption width.** The run history (§J.1) will store `format:
   2` records from day one of the side-car DB, so no `format: 1` reader exists
   in the native engine. — **Recommendation: confirm that no out-of-tree
   consumer of the `format: 1` block needs a compatibility window** (the
   55 fixtures and `rr_*` are re-contracted anyway per the clean-slate
   decision).
5. **`index-complete` vs the §J.4 gate (2026-10-28, I2).** The gate refuses an
   archive whose bytes disagree with its binpkg index row (`index-invalid`;
   `-Md` reports/repairs), but an archive with **no** index row is the
   unregistered named-path case and stands down (not refused) — §B.6 promises
   "index-complete archives" without defining that case. Should a named-path
   install of an unregistered archive refuse instead?
   — **Recommendation: keep standing down** (a named path is a deliberate
   user action and the index guards registered build outputs); if kept, §B.6
   should say so explicitly in the change that resolves this.

---

## M. Cutover amendments and deferrals (2026-10-14)

The Phase 5 cutover (engine of record = `gsa`; the fish engine frozen under
`tests/assets/` as an oracle) landed these amendments, each also marked in
place above. Nothing here is silent; the deferred items carry one line of
rationale each.

| Gap | Disposition | Where |
| --- | --- | --- |
| (a) `-U`/plan record conformance | **fixed**: budget scalars always integers (`0` when nothing dispatches), per-subject row collapse (order/plan/outcome one-to-one), the phantom `refused empty-list` row of a self-explaining refusal plan retired | §H.2 amendments; `gsa-model::RunRecord::render_machine`, `gsa-cli::record::collapse_txn_rows`, `gsa-cli::install` (self-explaining plans) |
| (b) `mirror_flags` vs the flag-rule table | **fixed by amendment**: the table now lists the full mirrored set (`--state-dir`/`--config`/`--no-register-ignorepkg`/`--no-prefetch`/`--prefetch-ahead`/`f` included — a resume that drops them changes behaviour) | §H.2 amendment |
| (c) G1 — repair-marker write half | **fixed (2026-10-28)**: the marker is staged by the provider's install step for every consumer its ABI refusal was suppressed for (`gsa-abi::rows` coverage via `later_installs`), written under `<state>/abi-repair/<consumer-id>` BEFORE the transaction and fail-closed on write error (`gsa_install::stage_repair_markers`); the surface rides the existing plan-row **reason** (`repair <consumer> <provider-id>` detail on the provider's row), never a new `plan` value — so no format bump (§L.2). The consume half landed 2026-10-14 and the fish oracle's K/L/M/N cases pin the semantics; the write half landed with the 2026-10-28 ABI-gate conformance pass (`AbiGate{rows,repairs}`, `decide_with_repairs`) | §E.3 note; `tests/abi-drift-install.sh` K/L/M/N (fish oracle) |
| (d) G2 outcome vocabulary | **fixed by documentation**: `planned\|success\|refused\|failed\|deferral\|interrupted` | §H.2 amendment |
| (d) G4 `--leaf=no` replay hazard | **fixed**: `--leaf` mirrors only in its true form; the negated spellings appear nowhere | §B.8/§H.2 amendments; `gsa-cli::record::build_plan_record` |
| G3 reason-key opacity | **fixed by documentation**: additive keys named | §H.3 amendment |
| G5 teardown grace knob | **closed by documentation**: `_GSA_STOP_GRACE_S`, non-roster fixture override | §K.3 amendment |
| G6 registration target conf | **closed by documentation**: `--config PATH`, default `/etc/pacman.conf` | §B.8 amendment |
| G8 preflight-refusal block shape | **closed by documentation**: the preflight-refusal and refusing-plan paths emit the FULL block (one plan and one outcome row per selected package, matching `order`) — the strict parser accepts no other shape | §H.2 amendment |
| G10 `--lane-job` flags grammar | **closed by documentation**: `check_flag_payload` grammar + the three forbidden verification-bypass tokens | §D.1 amendment |
| G11 workspace discovery | **closed by documentation**: `config/recipe-store.toml` found from the cwd upward; the frozen fish oracle is the one self-located exception | §B.8 amendment |
| G12 parser strictness | **closed by documentation**: the strict `format: 2` rules (no blank lines/control characters, no duplicate scalars/rows/continuation keys, plan/outcome rows agree with `order`, `rc` is the status's lane code or `-`, all four sections required, unknown continuation keys rejected, extension scalars accepted) are the normative reading, implemented by `tests/lib/rr-v2.bash rr2_body` | §H.2 amendment |
| G7 phase mapping | **no action needed**: the phases were the migration plan's, not the contract's; the inventory assigned them and all five have landed | the fixture inventory, now archived in git history |
| G9 v2 prose spec | **deferred**: prose wording is pinned in exactly one rendering test only (§L.5); a normative prose spec is a design task, not a cutover fix | §L.5 |
| selection-source grammar (G2 half) | **fixed by documentation**: `sets=<…> leaf=<yes\|no> range=<…>` | §H.2 amendment |

*Amendment (2026-11-30, §B.3, §B.7, §B.11 and §J.1 package ownership).*
GSA-generated makepkg configuration sets `PACKAGER='gsa'` after site
configuration. Pacman owns the installed database, install reasons and
transactions. With dynamic IgnorePkg registration enabled (rule 9), each
successful install transaction records verified outputs in the versioned
`ownership.json` under the state root, keyed by canonical pacman DB path.
A checked skip or registration opt-out creates no claim. Legacy protection
entries and archive metadata alone establish no ownership.

`gsa -Qd [<pkgname>…]` reports ownership or shows stored and live required
runtime dependency chains and reverse edges in the tracked graph. Edges
include version-compatible installed providers of virtual capabilities.
Multiple providers are alternatives. An unsatisfied requirement is
unresolved. `gsa -Md --refresh-ownership` refreshes the snapshot under the
run lock and retires removed or replaced entries. Both commands accept
`--config` and `--state-dir`. Refresh supports `--dry-run` and is independent
of `-Md --fix`. An incomplete local DB read prevents reconciliation. A
post-transaction bookkeeping failure is reported without changing the
landed transaction's outcome or replacing the prior snapshot.

*Amendment (2026-11-30, replay of confirmed ownership writes).* After a
successful pacman transaction, GSA saves an identity-bound ownership receipt
before rebuilding the dependency snapshot. The shared transaction executor
holds the GSA pacman mutex through both writes. If reconciliation fails, a later
`-Md --refresh-ownership` can replay the receipt. It discards receipts for
removed or replaced entries and clears receipts only after the snapshot is
saved. Ownership queries, managed build selection and update discovery
recognize matching receipts before maintenance refreshes the snapshot. This recovery starts once
the receipt has been saved.

*Amendment (2026-11-30, installed consumer selection in managed stores).*
For recipe-local stores and catalog-backed work, ordinary consumer expansion
uses GSA recipe ownership reconciled with live pacman entries. A stock package
with a matching output name remains part of the live ABI safety view.
Legacy topology workspaces retain their installed-name selection rule.

*Amendment (2026-11-30, opt-in recipe catalog completion).* When
`recipe_manifest_url` is configured, recipe target, output and group
completion use the HTTPS catalog. Only those completion positions consult the
catalog. The unprivileged invocation uses its own `$XDG_CACHE_HOME/gsa/catalogs`
or `~/.cache/gsa/catalogs`. Entries are keyed by URL.

*Amendment (2026-12-22, asynchronous completion refresh).* The foreground
returns validated cached candidates and performs no network operations.
An absent or invalid cache contributes no recipe candidates. For missing,
invalid or hour-old entries, an unprivileged invocation can start a detached
`--refresh-completion-catalog <url>` worker with a one-second transport bound.
The worker takes a per-URL nonblocking lock and rechecks freshness and retry
eligibility under that lock. After a failed refresh it waits at least one
minute before another attempt. Failed downloads and invalid publications
leave the last good cache usable. Privileged invocations skip catalog
completion. Completion still exits zero and emits no diagnostics on failure.
Report refresh retains its separate policy.

The Fish wrapper evaluates `--complete` once per request. It preserves tab
separators for descriptions and hands `#mode files` to Fish's path completion.

*Amendment (2026-11-30, pacman database refresh).* `-Sy [--config PATH]`
requires root and runs `pacman -Sy` with the selected pacman configuration.
It takes no recipe targets or ranges, opens no recipe workspace, and emits
no GSA build record. Pacman owns the transaction output and process status.
The pre-build recipe preparation pass remains in the build pipeline.

*Amendment (2026-11-30, recipe catalog publication gate).*
The hidden tooling seam `--check-recipe-catalog <manifest-path>` validates a local catalog without
evaluating or fetching recipe code. It validates the shared declarative
policy and uses the recipe-local topology resolver to reject invalid
records, ambiguous providers, and dependency cycles. It exits 0 on a valid
catalog and 2 with a diagnostic on failure.


*Amendment (2026-12-18, remote catalog freshness).* Unpinned catalog
builds, fetches and update checks including unprivileged `-Qu` request HTTP
revalidation and require a valid remote manifest. A failed refresh stops
selection. This includes build plans. Completion remains advisory. An
explicit digest replay announces that it bypasses remote refresh.

For the built-in URL the build user fetches Git commit and tree metadata
without a checkout, starting at depth one. The manifest at that exact
commit must match its Git blob. Each package directory must have exactly
one catalog entry with a matching `source_tree` Git tree ID. Shared policy
files must match the paths and blob contents at the same commit. The remote head
must equal or descend from the last head accepted in this cache. Custom HTTPS URLs carry no Git origin
and use manifest validation alone.

*Amendment (2026-12-22, catalog and build evidence reuse).* The built-in
catalog may reuse cached manifest bytes when the freshly confirmed remote
head equals the accepted head and those bytes match its manifest blob.
Tree and shared-policy validation still apply. An unpinned interactive build
announces the publication check as it begins. Plain doctor reads cached
catalog metadata for diagnostics even when invoked as root. Unpinned root
metadata reports (`-Qt`, `-Sl`, `-Qg`, `-Qi`, `-Qa`, and recipe-backed
`-Qb`) also use the cached catalog. Repair still verifies the publication
before applying recipe repairs.

Curated startup carries the parsed workspace through selection. The
installed census establishes file-list readability before consumer
expansion and derives owned paths when the ABI wave needs them. `-Q`,
`-Qs` and `-Qi` read installed descriptors without reading file lists.
Each recipe establishes its effective compiler identity before the drift gate.

Staging checks the SHA-256 of cached and downloaded bundles, the parsed
`gsa.toml` and split `.SRCINFO` against the selected entry and, for the
built-in catalog with tree IDs, all staged files and executable bits against
that Git tree. The optional `source_links` map records original relative link
targets. Their staged regular copies must match the tracked targets. On a
download, digest or declaration mismatch the unpinned staging helper
rechecks publication once for diagnostics. It never replaces a locked
selection. A corrupt cached bundle is ignored and replaced on a successful
verified download.

*Amendment (2026-11-30, catalog-backed build and update).* With
`recipe_manifest_url` set, `-Sl`, `-Qt`, `-Qg` and build selection read the
catalog metadata. Build runs select the scope with the existing graph and
fetch or reuse the verified archives for the selected lanes. The build user
expands them in per-run staging and the existing scheduler consumes that
staging. Source preparation still verifies release inputs. A catalog lane
with unverifiable upstream inputs defers so independent lanes can proceed.
With `--no-sync`, the catalog recipe retains its staged versions, pins and
checksums. The normal source verification still applies.

*Amendment (2026-12-19, stable preparation and pre-dispatch deferrals; rules
63 and 72).* A stable recipe's missing Arch lookup names and failed provider
queries defer as `upstream-unverified` and name the lookup in the diagnostic.
A stable declaration without a literal version refuses as `sync-refused`.
A build-time stock version bump that leaves the primary Git tag or commit
unchanged defers as `anchoring-refused` and restores the staged version.
A failed restore refuses the run.
Defective rewrites and published checksum disagreements refuse the run before
dispatch regardless of recipe selection source. A consumer parked by a
pre-dispatch deferral keeps `waits-on-deferred` even if preparation also
determined that the consumer would defer.
*Amendment (2026-12-19, preparation, acquisition and archive selection;
rules 20, 63 and 71).* Host prerequisite queries use the effective toolchain
of lanes the scheduler can initially build. Git ancestry and ref probe
errors defer a snapshot as source-unfetchable. A present pkgver() that fails
during evaluation refuses as sync-refused. Git freshness and external
checkout waits have deadlines. External lookup follows an unknown local
target, and a failed provider operation refuses with its context. Archive
review distinguishes lack of a terminal from a decline. An automatically
selected ABI consumer requires a complete readable archive set.

The `version-sync=nvchecker` recipe tag still selects the pre-build source
tracker for stable lanes. Stable update discovery uses the Arch mapping. A
stock lookup name does not authorize rewriting a newer staged content version
to older stock sources.

In catalog mode, `-Syu` runs pacman's stock upgrade before checking current
GSA ownership. `-Su` uses the existing pacman sync databases. Stable output
checks use the declared Arch package mapping and pacman version comparison.
Development checks use revision evidence copied from digest-bound archive
sidecars into ownership when an install lands. Weekly snapshot checks use
the existing Monday-boundary resolver. Once accepted, rebuilds run through
`-S` with the catalog already selected. A dry run skips the stock transaction
and weekly snapshot materialization.

*Amendment (2026-12-07, ownership-based updates without a catalog).* A local
workspace with `config/recipe-store.toml` uses its recipe metadata for the
same stable, development and weekly snapshot update policies. A recipe
without an update policy is compared by its staged `.SRCINFO` version.
For a build, GSA stages the selected local recipe before preparing sources.
`-Qu` shares the ownership-based selection with `-Su` and `-Syu`. Those
commands check recorded official and AUR owners even when no recipe
workspace is available. AUR updates consider the packaging revision and
the recorded VCS source revisions. A dry run skips the stock transaction
and weekly snapshot materialization.

*Amendment (2026-11-30, external source builds).* An explicit package target
of `-S` resolves against the configured GSA catalog or local workspace first,
then enabled official Arch sync databases, then AUR. Official downloads use
the Arch packaging release tag matching the sync version. An exact name
takes precedence over virtual providers within a source. An explicitly
selected provider resolves an ambiguity within that source. A failed lookup
or a failed fetch refuses the plan. Groups, sets and range anchors keep the
GSA selection rules. Explicit package targets can run without a local GSA
store.

Official and AUR Git caches are keyed by source and package base under the
build user's `$XDG_CACHE_HOME/gsa/recipes` (default `~/.cache/gsa/recipes`).
A build uses a separate staged copy of the pinned tree. Resolution requires
committed `.SRCINFO` and reads it without evaluating the PKGBUILD. The
resolver takes architecture and split outputs into account, uses installed
satisfying providers, and resolves missing runtime and build dependencies
recursively as source lanes. Official and AUR lanes enable checks and
resolve their check dependencies. `--leaf` still adds the required source
lanes. These lanes build without makepkg's automatic binary dependency
installation. External lanes build from the selected revision even when
`--skip` or `--skip-built` is used for other lanes.

Before external source preparation, show the source, package base, commit
and inferred dependency bindings. AUR execution requires approval of the
exact revision after displaying its files or its diff from the last approved
revision. Persist interactive approvals in the build user's
`$XDG_STATE_HOME/gsa/aur-approvals` (default `~/.local/state/gsa/aur-approvals`).
For unattended use, repeat `--aur-pin PKGBASE=COMMIT` for each new AUR
revision. The full Git commit must match the resolution. A dry run can fetch
metadata and populate Git caches, and skips recipe execution and package
transactions.

The normal archive and ABI gates apply to external builds before pacman
installs their selected split outputs. When a tracked transaction lands,
record recipe provenance and planned dependency bindings in GSA ownership.
`-Qd` exposes them with the installed runtime dependency graph. This
amendment adds external resolution to `-S` and its dry run. Completion and
`-Su/-Syu` keep their existing discovery and upgrade scopes.

*Amendment (2026-12-18, recipe archive security).* After source verification
and any AUR revision approval, the build user preflights the entire tar
from a catalog bundle or pinned official or AUR checkout. Required recipe
files must be regular files. Allow ordinary files, directories and direct
relative links resolved inside the recipe. Install links last. Reject unsafe
names, duplicate or conflicting paths, absolute or escaping links, links
through other links, directory aliases containing links, recursive links,
hard links and special entries.
An unresolved internal relative link requires separate default-no consent
at interactive build or fetch time. Neither revision pins nor
`--noconfirm` grant it. Consent covers only the in-memory archive at
this staging step. Unattended runs and background snapshot checks refuse
such entries.

For reviewable or blocked entries, retain the input tar, an escaped tree,
JSON findings and inert file copies under a private build-user directory
in `/tmp`. Display the tree on stderr before asking. A blocked entry
precludes approval. Malformed or over-limit archives and inspection errors
fail closed. Bound the index to 65,536 entries, 4 MiB of combined entry and
link names, 128 components per path or target and link targets below
4096 bytes. Existing download, digest and decompression limits still apply.

*Amendment (2026-12-18, interactive AUR revision review).* When no previous
approval is available locally, show the full pinned PKGBUILD followed by
the remaining files as an initial patch. Otherwise show the revision diff.
Escape terminal controls before optional highlighting. Run the renderer,
`bat` and `less` as the build user. Keep the two-argument
`--diff-external-recipe` output a plain patch. The interactive review uses
stderr, respects the engine colour setting and falls back to plain or inline
output when optional tools are absent. Closing the pager returns to a
separate default-no confirmation for the displayed base and commit.
A failed review cannot grant approval.


*Amendment (2026-12-15, external split-output selection).* Official and
AUR recipes build once per package base. Make and enabled check requirements
apply to the build. Runtime resolution starts from requested or required
outputs and follows their dependencies transitively, including siblings
selected later by other consumers. A build-only edge within the base or a
runtime edge of an unselected sibling cannot authorize installation,
ownership or IgnorePkg protection of another output. For these filtered
transactions rule 9 registers only accepted output names. The package base
is protected only when it is itself an accepted output.

*Amendment (2026-11-30, external ownership in catalog updates).* In
catalog mode, an unfiltered `-Su` or `-Syu` checks recorded official
outputs against the sync version and recorded AUR package bases against
their packaging revision. Candidates retain the source, package base and
resolved revision through the build plan. AUR revision approval and the
normal ABI and transaction gates apply. An accepted AUR revision can
trigger an install at the existing package version. An explicit installed
external output or package base narrows discovery to that package. Catalog
recipe names retain precedence. Index ranges apply to catalog-only scopes.
After approval succeeds, the continuation records the approved AUR revisions
as `--aur-pin` arguments. Continuations for explicit official outputs also
carry `GSA_OFFICIAL_RECIPE_PINS` and refuse if a package's source or packaging
commit differs on replay. A dry run does not grant or create approval.


*Amendment (2026-11-30, external prerequisites of named catalog recipes).*
A named catalog recipe in an unrestricted, non-leaf selection can pull in
an AUR source prerequisite. GSA considers authored catalog provider edges,
installed satisfiers and available official binaries when resolving the
requirement. A source prerequisite enters the build plan and remains subject
to normal revision approval, ABI verification and transaction checks.

*Amendment (2026-11-30, catalog group and range prerequisite scope).* When
all requested roots resolve in the catalog, dependency discovery uses the
same group, installed consumer and index-range selection as the build.
Interactive `@app` waits for confirmed app choices before resolving their
dependencies.

*Amendment (2026-12-01, catalog-backed fetch-only runs).*
When a catalog is configured, `-Sw` resolves the selected recipes and
missing prerequisites through the build planner and stages the selected
bundles and approved external checkouts before verifying sources. It accepts
`--config PATH` for the dependency database view and `--aur-pin
PKGBASE=COMMIT` for revision approval. A dry run resolves recipe metadata
without staging bundles or verifying their sources. A continuation pins the
catalog digest and any explicitly selected official recipe revisions.

*Amendment (2026-12-01, catalog-backed update queries).*
With a recipe catalog configured, `-Qu [--config PATH]` checks current
GSA ownership using the same stable, development, official and AUR
candidate discovery as the update planner. It lists one rebuild target
per line and sends evidence and deferred checks to stderr. Like an update
dry run, it leaves weekly snapshot materialization to an update run.
It performs no package transaction.

*Amendment (2026-12-19, checkout-free maintenance and archive installation, §§B.3–B.7, D.1, E.4, J.2).*
A configured manifest takes precedence over a development checkout. Otherwise
the ordinary project, cwd and default catalog selection applies. Standalone
targets retain their own root. Catalog paths describe metadata and confer no
access to like-named directories under cwd.

- History and direct log reads, retention and pruning use state alone.
  Log aliases use recipe resolution. Doctor checks state, locks, the local
  database and indexed archives offline. An absent catalog cache leaves
  mirror and orphan discovery incomplete, explicitly reported. A warm
  doctor repair revalidates declarations first. Verification failure skips
  recipe repairs with a warning and still permits independent repairs.
  Ownership reconciliation remains a separate operation.
- Catalog audit reports state and runtime findings, adding declared remote
  sums and version skew with cached metadata. The coverage row identifies
  checks requiring a developer checkout. A missing cache never implies
  clean recipe coverage. Reports using expired metadata warn on stderr.
  Completion remains silent. The internal build-user helper
  `--read-recipe-catalog URL --cached` reads without network access and
  returns one TTL byte (0 expired or 1 fresh) followed by validated JSON.
  This advisory result cannot authorize a destructive operation.
- World and user-set listings retain persisted members offline and disclose
  unchecked drift. Literal persisted IDs remain removable after retirement.
  Current owned outputs can resolve to their recipe when no catalog name
  matches. Catalog IgnorePkg reconciliation includes current ownership
  evidence even after archive pruning. A declaration alone cannot backfill a
  stock package. Incomplete installed evidence blocks destructive pruning.
- Catalog cleanup uses the configured build layout, index and declared
  sources. Shared targets and unverified mirror directories are protected.
  Mirror deduplication uses existing source mirrors with matching origins.
  Confirmation, run protection and privilege rules still apply.
- Catalog `-U` (including plans and explicit archives) requires verified
  metadata or a pinned replay for ABI planning. It materializes declarations
  and policy temporarily without downloading recipe bundles. Bulk `-Ua`
  enumerates the current catalog. Retired and external archives require
  explicit paths. The split completeness checks for recipe references
  remain mandatory. Install QA uses the selected project and reports
  incomplete recipe coverage in prose without changing the machine block.
