//! The install pipeline (contract §E, §I, §K): ONE decision seam producing
//! typed `DecisionRow`s, then the transaction executor (`pacman -U`
//! subprocesses, `sudo -n` only) and the dynamic IgnorePkg registration.
//!
//! "One decision, one seam" (`AGENTS.md` rule 20): `decide()` computes
//! the transaction plan ONCE as typed rows (`install|skip|refuse|noop|parked`,
//! §E.3) with the §E.5 rc contract (0 plan / 1 refusal / 2 bad usage held by
//! the caller). Rendering and execution never re-decide. The hidden
//! `--install-decide` seam prints exactly these rows and touches nothing else
//! — no pacman, sudo, flock, or makepkg (§D.1).
//!
//! Every gate is fail-closed (rule 25(h)): a `refuse` row means no `pacman`
//! call happens anywhere downstream of it.

pub mod exec;
pub mod gates;
pub mod localdb;
pub mod managed;
pub mod register;

use std::path::{Path, PathBuf};

pub use exec::{execute_txn, preflight_installs, TxnOutcome, TxnRequest};
pub use localdb::{pacman_db_root, pacman_db_root_for, InstalledPackage, LocalDb};
pub use register::{names_for_archive, register_ignorepkg, RegisterReport};

use gsa_model::{Decision, DecisionRow};
use gsa_recipe::pkginfo::{read_pkginfo, Pkginfo};

use gates::AbiExclusions;

/// The decision mode (contract §D.1, §E): `checked` applies the same-version
/// already-installed skip; `force` bypasses it (always `pacman -U`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DecideMode {
    #[default]
    Checked,
    Force,
}

/// Parse the seam's mode word. Unknown modes are usage-class (rc 2).
pub fn decide_mode(word: &str) -> Result<DecideMode, String> {
    match word {
        "checked" => Ok(DecideMode::Checked),
        "force" => Ok(DecideMode::Force),
        other => Err(format!(
            "--install-decide: unknown mode '{other}' (want checked|force)"
        )),
    }
}

/// What an empty candidate list means (§B.6, §E.3): a refusal under `-S`
/// (checked), a `noop empty-list` under `-Ua` (force).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EmptyListPolicy {
    Refuse,
    #[default]
    Noop,
}

/// One archive candidate: a built package archive beside its recipe (house
/// layout, `PKGDEST=$startdir`), or an explicit `-U <archive-path>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub archive: PathBuf,
    /// The recipe directory beside this archive, when there is one — the
    /// second name authority (rule 9) and the PGO-instrumentation witness.
    pub recipe_dir: Option<PathBuf>,
    /// Whether `recipe_dir` is the workspace recipe DISCOVERY found for this
    /// archive (`true`), or merely the directory an operator-named path sits
    /// in (`false`). Only a discovered recipe's "it is instrumented"
    /// declaration is trusted; a neighbour `PKGBUILD` proves nothing about
    /// bytes that came from anywhere, and trusting it stood the PGO payload
    /// scan down (blind review, 2026-11-11).
    pub recipe_trusted: bool,
}

/// Everything the decision needs beyond the candidates and the installed DB.
#[derive(Clone, Debug, Default)]
pub struct DecisionContext {
    pub mode: DecideMode,
    /// What a zero-candidate plan means (§B.6).
    pub empty_list: EmptyListPolicy,
    /// Subjects strictly after this provider in the run's canonical BUILD
    /// order — rule 25(d)'s
    /// coverage test is order truth ("the consumer sits strictly after the
    /// provider in the run order"), never a landed/pending remainder:
    /// parallel lanes finish out of order, and an early-landed consumer is
    /// still covered by the order the run must honor. In-run repair coverage
    /// for the ABI gate — never a license to skip a
    /// gate for the archive itself. RECIPE IDS (the canonical repair-marker
    /// key, §E.3 gap-G1 `<consumer-id>`); the gate matches them against the
    /// consumers' resolved recipe ids, never raw pkgnames.
    pub later_installs: Vec<String>,
    /// Workspace output name → owning recipe id (rule 25(d), §E.3 gap-G1):
    /// the ONE key-space map so the forced-rebuild marker file name,
    /// prepare's freshness-gate lookup, the post-install clear and the
    /// `later_installs` coverage check all use the same key — split outputs
    /// (several pkgnames per recipe) resolve to their shared recipe id.
    /// Threaded from the callers that hold the graph; EMPTY (the order-blind
    /// `--install-decide` seam) falls every name back to itself — the marker
    /// key is then the name the seam CAN name, never a dropped repair.
    pub recipe_of_name: std::collections::BTreeMap<String, String>,
    /// Workspace recipe OUTPUT names (`pkgbase` + `pkgname`s of every
    /// committed recipe, restricted to selected external outputs). The ABI gate's class split (§E.3): a pinner whose
    /// name is a workspace output stays with the consumer logic — only
    /// out-of-tree pinners are `abi-stock-pinner`.
    pub workspace_names: std::collections::BTreeSet<String>,
    /// Subjects parked before install (cone-stop `waits-on-failed`,
    /// `waits-on-deferred`, or a deferral key). A parked subject's row is
    /// `parked <reason>` and is never installed or probed (§E.3).
    pub parks: Vec<(String, String)>,
    /// Tier-2 ABI exclusions registry override (`config/abi-exclusions.conf`
    /// shape, rule 25(f)) — tests point this at a fixture registry. `None`
    /// resolves `config/abi-exclusions.conf` by walking up from the first
    /// candidate's recipe directory; absent there means the empty registry
    /// (synthetic workspaces).
    pub abi_exclusions: Option<PathBuf>,
    /// Subjects computed into an ABI rebuild wave (`docs/plans/plan-native-pm.md` §4.3):
    /// a wave member's same-version skip is suppressed — the wave must land
    /// wholly, so its archive installs even when the exact version is
    /// already present. Gates are untouched (force never bypasses them).
    pub wave_heal: Vec<String>,
    /// The state root whose hash-bound binpkg index the §J.4 gate consults
    /// (`index-invalid`: an archive whose bytes disagree with its row never
    /// installs). `None` = no consultation (the order-blind
    /// `--install-decide` seam and standalone plans).
    pub state_dir: Option<PathBuf>,
    /// Repo archives the operator put in THIS transaction (`--with`, issue
    /// #6): transaction membership for the ABI gate, plus bytes the gate
    /// verifies. Empty on every plan that transacts only built archives.
    pub with: Vec<WithArchive>,
}

/// The discovery result for one recipe directory (house layout: archives
/// beside the recipe; `gsa -U <ref>` and the `-S` per-package install both
/// consume this).
#[derive(Clone, Debug)]
pub struct RecipeArchives {
    pub recipe_dir: PathBuf,
    /// The chosen archive per expected pkgname (by `.PKGINFO` truth):
    /// version-ranked, and one version-coherent set whenever the on-disk
    /// rows admit one.
    pub candidates: Vec<Candidate>,
    /// Expected pkgnames (committed `.SRCINFO`) with no eligible archive —
    /// non-empty means `refuse partial-set <pkgdir> <missing>…`.
    pub missing: Vec<String>,
    /// The chosen set mixes full versions — `refuse partial-set … mixed-versions`.
    pub mixed_versions: bool,
    /// Archives that LOOK like this recipe's own output (filename stem) but
    /// whose `.PKGINFO` cannot be read. Not candidates — and not absent
    /// either (rule 71): a `-U <ref>` that finds only these must refuse
    /// `unreadable <path>`, never report the empty list a Force run turns
    /// into a silent `noop` success (blind-review finding, 2026-11-11: a
    /// truncated archive made `-Uf` exit 0 installing nothing).
    pub unreadable: Vec<(PathBuf, String)>,
}

/// How discovery ranks same-name candidates.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Rank {
    /// Highest canonical version first (install/claim selection — the
    /// default; equal versions fall to newest mtime, `vercmp` non-answers to
    /// the mtime order).
    Version,
    /// Newest mtime first — build REGISTRATION's rank, not a selection: a
    /// finished build registers the outputs it just wrote (the newest files
    /// in the scan set), never the version-ranked winner. A stale
    /// higher-version archive lying beside the recipe must not become that
    /// build's row — the retention sweep would then protect the stale file
    /// and delete the fresh one (gsa-state-v2's in-flight-guard section).
    Mtime,
}

/// The output names a recipe declares without committed `.SRCINFO`: the
/// PKGBUILD's own `pkgname` (scalar or split array), else the recipe
/// directory's final component. An absent PKGBUILD falls back to the directory
/// name; an unreadable PKGBUILD propagates `Err` (`F-INS-09`).
fn declared_names(recipe_dir: &Path) -> Result<Vec<String>, String> {
    let pkgbuild = recipe_dir.join("PKGBUILD");
    if let Some(text) = gsa_model::read::optional(&pkgbuild)? {
        let scan = gsa_recipe::scan_pkgbuild(&text);
        let names = match scan.vars.get("pkgname") {
            Some(gsa_recipe::ScanValue::Scalar(name)) => vec![name.clone()],
            Some(gsa_recipe::ScanValue::Array(names)) => names.clone(),
            None => Vec::new(),
        };
        let names: Vec<String> = names
            .into_iter()
            .map(|name| {
                name.trim_matches(|c| c == '"' || c == '\'')
                    .trim()
                    .to_string()
            })
            .filter(|name| !name.is_empty())
            .collect();
        if !names.is_empty() {
            return Ok(names);
        }
    }
    Ok(recipe_dir
        .file_name()
        .map(|name| vec![name.to_string_lossy().into_owned()])
        .unwrap_or_default())
}

/// Discover one recipe's best-ranked archive set. Archives are matched by
/// their own `.PKGINFO` (never a glob-all fallback, rule 11) and each
/// archive is chosen version-first per expected pkgname (highest canonical
/// version, newest mtime on a version tie, mtime order whenever `vercmp`
/// cannot rank — never string order). An archive whose `.PKGINFO`
/// cannot be read is NOT a candidate here; the decision seam reports it per
/// rule 25(h) + rule 71 (`refuse unreadable-pkginfo` / `refuse discover-failed`).
pub fn discover_recipe(recipe_dir: &Path) -> Result<RecipeArchives, String> {
    discover_recipe_ranked(recipe_dir, Rank::Version)
}

/// [`discover_recipe`] with an explicit ranking policy (see [`Rank`]).
pub fn discover_recipe_ranked(recipe_dir: &Path, rank: Rank) -> Result<RecipeArchives, String> {
    // Expected output names: the committed `.SRCINFO`'s `pkgname` lines —
    // the names built archives actually carry (a recipe whose pkgbase
    // differs from its outputs must never demand an archive named after the
    // pkgbase) — falling back to pkgbase for a base-only record.
    // An ABSENT `.SRCINFO` is legitimate (a base-only record) and means no
    // expectation — but a committed one that cannot be read or parsed is
    // damage: with `expected` empty every readable archive is eligible and
    // the `partial-set` refusal can never fire. Hard error; the caller turns
    // it into a `refuse discover-failed` row (§E.3), never a widened set.
    let mut expected: Vec<String> = Vec::new();
    let srcinfo_path = recipe_dir.join(".SRCINFO");
    if let Some(text) = gsa_model::read::optional(&srcinfo_path)? {
        let origin = srcinfo_path.to_string_lossy().into_owned();
        let info = gsa_recipe::parse_srcinfo(&text, &origin).map_err(|error| {
            format!(
                "cannot parse the committed metadata {}: {error}",
                srcinfo_path.display()
            )
        })?;
        if !info.pkgnames.is_empty() {
            expected = info.pkgnames.clone();
        } else if let Some(base) = info.pkgbase.clone() {
            expected.push(base);
        }
    }
    if expected.is_empty() {
        // No committed metadata: expect what the PKGBUILD itself declares,
        // else the recipe directory's name. "No expectation" used to mean
        // "every readable archive in the scan set", which was this recipe's
        // own tree before the shared PKGDEST — with a shared cache it claims
        // the whole cache and refuses as `mixed-versions` (2026-11-11).
        expected = declared_names(recipe_dir)?;
    }

    // The chosen archive per expected pkgname, matched by the archive's own
    // `.PKGINFO` truth (never a glob-all fallback, rule 11). An archive
    // whose `.PKGINFO` cannot be read is NOT a candidate here (rule 25(h):
    // direct-archive seams report it via decide() gate 1).
    // W4: archives live in the shared build-user `PKGDEST`; the recipe dir
    // stays in the scan set (pre-W4 trees and fixture stubs write there —
    // contract §J.2) and `.PKGINFO` truth keeps the shared dir from handing
    // over another recipe's archive. The layout comes from the engine's ONE
    // error policy (`build_layout_for_run`): an unusable layout is FATAL for
    // discovery — never a silent fall back to recipe-dir-only trees the
    // build half would not have written to.
    let layout = gsa_model::config::build_layout_for_run()?;
    let scan_dirs = gsa_model::config::archive_dirs(recipe_dir, &layout);
    let mut by_name: Vec<(String, std::time::SystemTime, PathBuf, String)> = Vec::new();
    let mut unreadable: Vec<(PathBuf, String)> = Vec::new();
    let mut scanned = false;
    for scan_dir in &scan_dirs {
        let entries = match std::fs::read_dir(scan_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(format!(
                    "cannot read archive dir {}: {error}",
                    scan_dir.display()
                ));
            }
        };
        scanned = true;
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            // Only a DIRECTORY is not an archive. A symlink loop, a dangling
            // link or an unreadable file answers `is_file()` false, and
            // skipping those as "absent" stood the damaged-archive report
            // down (rule 71; round-2 audit, F-R2-B-04).
            //
            // `!is_dir()` alone would also admit FIFOs, sockets and device
            // nodes: opening a writer-less FIFO BLOCKS forever, hanging the
            // whole plan. So the entry must be a regular file or a symlink
            // that resolves to one — and one whose `stat` FAILS (dangling
            // link, loop, EACCES) still proceeds, because that is exactly
            // the damaged archive the report must name.
            if !name.ends_with(".pkg.tar.zst") {
                continue;
            }
            if let Ok(meta) = std::fs::metadata(&path) {
                if !meta.is_file() {
                    continue;
                }
            }
            let pkginfo = match read_pkginfo(&path) {
                Ok(pkginfo) => pkginfo,
                Err(error) => {
                    // Unreadable is not absent (rule 71) — but only a file
                    // that claims one of THIS recipe's names is ours to
                    // report; a shared PKGDEST holds other recipes' files.
                    let ours = expected.is_empty()
                        || expected.iter().any(|want| {
                            name.strip_prefix(want.as_str())
                                .is_some_and(|rest| rest.starts_with('-'))
                        });
                    // Only a DAMAGED file is reportable: a valid archive
                    // whose metadata is missing or malformed is "not a
                    // package" (ineligible, as before — `-Qp` reports the
                    // metadata defect), while a truncated one is a file the
                    // user named and must be told about.
                    if ours && matches!(error, gsa_recipe::pkginfo::PkginfoError::Io(_)) {
                        unreadable.push((path.clone(), error.to_string()));
                    }
                    continue;
                }
            };
            if !expected.is_empty() && !expected.contains(&pkginfo.pkgname) {
                continue;
            }
            let mtime = std::fs::metadata(&path)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            by_name.push((pkginfo.pkgname, mtime, path, pkginfo.version));
        }
    }
    if !scanned {
        return Err(format!(
            "cannot read recipe dir {}: no archive location is readable",
            recipe_dir.display()
        ));
    }

    let mut names_in_order: Vec<String> = expected.clone();
    if names_in_order.is_empty() {
        names_in_order = by_name.iter().map(|(n, ..)| n.clone()).collect();
        names_in_order.sort();
        names_in_order.dedup();
    }

    // Rank candidates version-first: `vercmp` decides, equal versions fall
    // to the newest mtime, and the mtime presort (path-tiebroken) survives
    // as the order for every pair `vercmp` cannot rank — including its total
    // absence, which must degrade to mtime order, never to string order
    // (epochs and 1.10-vs-1.9 defeat that). A stable sort over the presort
    // keeps every tie deterministic regardless of `read_dir` order.
    by_name.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.cmp(&b.2)));
    if rank == Rank::Version {
        by_name.sort_by(|a, b| gsa_recipe::pkginfo::version_rank(&a.3, &b.3));
    }

    // In Version rank a version-coherent set outranks per-name bests: split
    // outputs of one version must move together, and splicing a half-built
    // higher-version output into a complete lower-version set manufactures a
    // `partial-set … mixed-versions` refusal where the mtime-ranked chooser
    // installed a coherent set. When no single version covers every wanted
    // name, the per-name winners stand and the mixed refusal speaks — that
    // class predates this fix and must survive it. Mtime rank is the
    // pre-version-rank registration behaviour and stays per-name bests.
    let chosen_key: Option<String> = if rank == Rank::Version {
        let mut keys: Vec<(String, std::time::SystemTime)> = Vec::new();
        for row in &by_name {
            if let Some(entry) = keys.iter_mut().find(|entry| entry.0 == row.3) {
                if row.1 > entry.1 {
                    entry.1 = row.1;
                }
            } else {
                keys.push((row.3.clone(), row.1));
            }
        }
        keys.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        keys.sort_by(|a, b| gsa_recipe::pkginfo::version_rank(&a.0, &b.0));
        keys.iter().map(|(key, _)| key.clone()).find(|key| {
            names_in_order
                .iter()
                .filter(|want| by_name.iter().any(|row| &row.0 == *want))
                .all(|want| by_name.iter().any(|row| &row.0 == want && &row.3 == key))
        })
    } else {
        None
    };

    let mut candidates: Vec<Candidate> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    let mut versions: Vec<String> = Vec::new();
    for want in &names_in_order {
        let best = by_name
            .iter()
            .find(|row| &row.0 == want && chosen_key.as_deref().map_or(true, |key| row.3 == key));
        match best {
            Some((_, _, archive, version)) => {
                candidates.push(Candidate {
                    archive: archive.clone(),
                    recipe_dir: Some(recipe_dir.to_path_buf()),
                    recipe_trusted: true,
                });
                versions.push(version.clone());
            }
            None => missing.push(want.clone()),
        }
    }
    versions.sort();
    versions.dedup();

    Ok(RecipeArchives {
        unreadable,
        recipe_dir: recipe_dir.to_path_buf(),
        candidates,
        missing,
        mixed_versions: versions.len() > 1,
    })
}

/// The one decision function (contract §E.1). Produces one typed row per
/// candidate — full rows, never exceptions-only (§E.2) — gating in this
/// order: unreadable/name handling, empty list, PGO payload (§E.3 `pgo-*`),
/// ABI/provide (`abi-soname`, `abi-consumer`, `abi-stock-pinner`), the
/// package-internal NEEDED probe (rule 25(b)/(e) file-truth resolution),
/// the QA registry's install-refusing checks (§E.4 `refuse <keyword> …`),
/// then the checked same-version skip (`already-current`) or the force
/// branch (`install`).
///
/// `Err` is the "plan failed without a row" class: the caller renders a
/// single `refuse plan-failed` row (§E.3) and the seam exits 1 (§E.5).
pub fn decide(
    candidates: &[Candidate],
    ctx: &DecisionContext,
    db: &LocalDb,
) -> Result<Vec<DecisionRow>, String> {
    Ok(plan(candidates, ctx, db)?.rows())
}

/// [`decide`] plus the plan's in-run repair targets (rule 25(d)) — the
/// `-U` executor needs them to stage the forced-rebuild markers before its
/// transaction (§E.3 gap-G1).
pub fn decide_with_repairs(
    candidates: &[Candidate],
    ctx: &DecisionContext,
    db: &LocalDb,
) -> Result<(Vec<DecisionRow>, Vec<(String, String)>), String> {
    let plan = plan(candidates, ctx, db)?;
    let rows = plan.rows();
    Ok((rows, plan.repairs))
}

/// Stage the in-run repair forced-rebuild markers (rule 25(d); fish
/// `repair_marker_write`): one file per consumer under
/// `<state root>/abi-repair/<consumer-id>`, written by the provider's
/// install BEFORE the transaction lands and fail-closed — a marker that
/// cannot be recorded aborts the install with nothing mutated. `repairs`
/// carries the gate's canonical keys (recipe ids, §E.3 gap-G1), the same
/// key prepare's freshness gate reads and the consumer's own install
/// consumes. The write goes through the rule-19 write-time ownership gate
/// (§J.5): `O_NOFOLLOW` open + fstat of the very fd written, so a
/// final-component symlink swap can never redirect a root-owned write.
pub fn stage_repair_markers(state_dir: &Path, repairs: &[(String, String)]) -> Result<(), String> {
    if repairs.is_empty() {
        return Ok(());
    }
    let dir = state_dir.join("abi-repair");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("abi-repair markers: cannot create {}: {e}", dir.display()))?;
    for (consumer, provider) in repairs {
        let path = dir.join(consumer);
        let recorded = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let content = format!("provider={provider}\nrecorded={recorded}\n");
        // rule 19 / §J.5: a state-file write opens through the fd-based
        // ownership gate and writes through that checked fd only — never a
        // plain path write a symlink swap could redirect.
        let mut notes = Vec::new();
        let mut file = gsa_state::ownership_gate(&path, &mut notes)
            .map_err(|e| format!("abi-repair marker {}: {e}", path.display()))?;
        {
            use std::io::Write as _;
            // The gate hands back a checked APPEND handle; a re-staged
            // marker replaces its record (the read side is existence-only),
            // matching the plain write this gate replaced.
            file.set_len(0)
                .and_then(|_| file.write_all(content.as_bytes()))
                .map_err(|e| format!("abi-repair marker {}: {e}", path.display()))?;
        }
        // The gate's quarantine announcements are loud (rule 19) — a
        // relocated foreign file must never be a silent event.
        if !notes.is_empty() {
            eprint!("{}", String::from_utf8_lossy(&notes));
        }
    }
    Ok(())
}

/// The canonical forced-rebuild-marker key of one installed output name
/// (rule 25(d), §E.3 gap-G1 `<consumer-id>`): its owning recipe id when the
/// name resolves, else the name itself. The same rule keys the write side
/// (`AbiGate.repairs`), prepare's freshness-gate lookup and the post-install
/// consume — one key space, split outputs included.
pub fn repair_marker_key(
    recipe_of_name: &std::collections::BTreeMap<String, String>,
    pkgname: &str,
) -> String {
    recipe_of_name
        .get(pkgname)
        .cloned()
        .unwrap_or_else(|| pkgname.to_string())
}

/// Consume one forced-rebuild marker after the marked recipe's own install
/// landed (rule 25(d); fish `repair_markers_clear`). A consume failure is
/// loud but never fails the landed transaction — the read side then forces
/// one extra rebuild (the fail-closed direction).
pub fn consume_repair_marker(state_dir: &Path, marker_key: &str) {
    let marker = state_dir.join("abi-repair").join(marker_key);
    if marker.exists() {
        if let Err(error) = std::fs::remove_file(&marker) {
            gsa_model::diagnostic::note(&format!("abi-repair marker {} could not be consumed after install: {error} (the read side will mark {marker_key} for rebuild again)",
                marker.display()
            ));
        }
    }
}

/// One candidate's parsed identity plus its row block: the decision is
/// computed ONCE (rule 20) and this is the single intermediate the
/// renderer and the executor both consume — never a re-decision.
struct CandidatePlan {
    candidate: Candidate,
    /// The archive's own `.PKGINFO` truth, cached so registration
    /// (`names_for_archive`) never re-reads what the plan already read.
    pkginfo: Option<Pkginfo>,
    rows: Vec<DecisionRow>,
}

struct Plan {
    /// Plan-level rows (the empty-list row — no candidate to attach to).
    plan_rows: Vec<DecisionRow>,
    candidates: Vec<CandidatePlan>,
    /// In-run repair targets (rule 25(d)): `(consumer, provider)` pairs
    /// whose forced-rebuild markers the provider's install stages before
    /// the transaction (§E.3 gap-G1).
    repairs: Vec<(String, String)>,
    /// `--with` installed names the ABI gate actually needed: the archives
    /// that must join the one `pacman -U` so the coverage granted is real
    /// (§E.3 2026-11-20 amendment). Empty = the plan installs only what it
    /// built.
    with_used: Vec<String>,
    /// `(provider subject, out-of-tree name)` pairs the refusal stands on —
    /// the population the `abi-stock-upgrade` hint may name. Empty on a
    /// clean plan.
    stranded: Vec<(String, String)>,
    /// The moves those refusals stand on (the refusing candidate's drift):
    /// the hint verifies a cached stock archive against them.
    moved: Vec<gsa_abi::Drift>,
    /// The archives THIS plan judged as transaction members (non-parked,
    /// gate-1-surviving): the shipped-byte set the hint must verify against.
    /// Carried rather than recomputed, so a parked or unreadable sibling can
    /// never lend its bytes to a promise the plan would not keep.
    transaction: Vec<std::path::PathBuf>,
}

impl Plan {
    fn rows(&self) -> Vec<DecisionRow> {
        let mut rows = self.plan_rows.clone();
        for group in &self.candidates {
            rows.extend(group.rows.iter().cloned());
        }
        rows
    }

    fn refused(&self) -> bool {
        self.plan_rows
            .iter()
            .chain(self.candidates.iter().flat_map(|g| g.rows.iter()))
            .any(|r| r.decision == Decision::Refuse)
    }
}

fn row(subject: &str, decision: Decision, reason: impl Into<String>) -> DecisionRow {
    DecisionRow {
        subject: subject.to_string(),
        decision,
        reason: reason.into(),
    }
}

/// The second name authority (rule 9): the recipe directory's committed
/// `.SRCINFO` pkgbase + pkgnames.
///
/// An ABSENT `.SRCINFO` is a base-only record and answers with no names; a
/// committed one that cannot be read or parsed is damage, and answering
/// "no names" there would narrow the name chain — skipping the park and
/// index-validity lookups a name would have reached. `Err` carries the
/// damage and the caller refuses.
fn recipe_srcinfo_names(recipe_dir: Option<&Path>) -> Result<Vec<String>, String> {
    let Some(dir) = recipe_dir else {
        return Ok(Vec::new());
    };
    let path = dir.join(".SRCINFO");
    let text = match gsa_model::read::optional(&path)? {
        Some(text) => text,
        None => return Ok(Vec::new()),
    };
    let origin = path.to_string_lossy().into_owned();
    let info = gsa_recipe::parse_srcinfo(&text, &origin).map_err(|error| {
        format!(
            "cannot parse the committed metadata {}: {error}",
            path.display()
        )
    })?;
    let mut names = Vec::new();
    if let Some(base) = info.pkgbase {
        names.push(base);
    }
    for name in info.pkgnames {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    Ok(names)
}

/// The ABI subsystem's installed-ELF view over the parsed local DB — the
/// one conversion point; every ABI term (drift, link truth, stock pinners)
/// reads the same rows the decision seam already parsed.
pub fn abi_view(db: &LocalDb) -> gsa_abi::InstalledView {
    gsa_abi::InstalledView::new(db.packages().into_iter().map(|pkg| gsa_abi::InstalledPkg {
        name: pkg.name.clone(),
        version: pkg.version.clone(),
        provides: pkg.provides.clone(),
        depends: pkg.depends.clone(),
        files: pkg.files.clone(),
    }))
}

/// Locate the optional registry for archives without an associated recipe.
pub fn workspace_exclusions(root: &Path) -> Option<PathBuf> {
    let path = root.join("config").join("abi-exclusions.conf");
    match std::fs::symlink_metadata(&path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        _ => Some(path),
    }
}

fn resolve_exclusions(
    ctx: &DecisionContext,
    candidates: &[Candidate],
) -> Result<AbiExclusions, String> {
    if let Some(path) = &ctx.abi_exclusions {
        return AbiExclusions::load(path);
    }
    let start = candidates
        .iter()
        .find_map(|c| c.recipe_dir.as_deref())
        .or(None);
    match gates::find_repo_exclusions(start) {
        Some(path) => AbiExclusions::load(&path),
        None => Ok(AbiExclusions::default()),
    }
}

/// Checked-mode same-version skip (rule 11): exact canonical full-version
/// match AND an install date (local-DB entry dir mtime) not older than the
/// archive's mtime (nanosecond precision). Any doubt — no install date, no
/// readable archive mtime, no exact match — installs.
/// The checked-mode skip of one candidate, as the row reason — `None` when it
/// installs.
///
/// Two classes, both "do not transact this archive":
///
/// - `already-current <v>`: the exact version is installed and its install
///   date is not older than the archive file (re-installing would only
///   re-write identical bytes).
/// - `not-newer <v>`: the installed version is STRICTLY newer, verified with
///   `vercmp` (§E.3's checked mode is "skip identical-or-not-newer"; `-Uf`/
///   `-Sf` force). A checked `-U`/`-S` used to downgrade a live package from
///   a stale archive or a reverted `pkgrel` and report success
///   (blind-review 2026-11-11, distro-maintainer). A missing `vercmp` must
///   never guess an order — the archive installs, as before.
fn already_current(info: &Pkginfo, archive: &Path, db: &LocalDb) -> Option<String> {
    let installed = db.get(&info.pkgname)?;
    if installed.version != info.version {
        let installed_canonical = gsa_recipe::pkginfo::canonical_version(&installed.version);
        let archive_canonical = gsa_recipe::pkginfo::canonical_version(&info.version);
        return match gsa_recipe::sync::vercmp(&installed_canonical, &archive_canonical) {
            Some(order) if order > 0 => Some(format!("not-newer {}", installed.version)),
            _ => None,
        };
    }
    let install_date = installed.install_date?;
    let archive_mtime = std::fs::metadata(archive).ok()?.modified().ok()?;
    if install_date >= archive_mtime {
        Some(format!("already-current {}", installed.version))
    } else {
        None
    }
}

/// The QA gate (contract §E.4): the check registry's install-refusing
/// checks — and only those — extend the ONE decision seam's row stream with
/// `refuse <keyword> …` rows (`gsa_qa::gate`; report-severity checks cannot
/// reach that conversion at all). The input is one candidate's archive plus
/// the recipe beside it (both name authorities, rule 9) and the installed
/// DB. An ABSENT committed `.SRCINFO` leaves the check nothing to compare
/// (legitimate for a base-only record, and discovery's `partial-set` covers
/// the rest); an unreadable or unparseable one must NOT stand the gate down
/// — it emits `refuse discover-failed`, the same class discovery raises.
fn qa_refusals(candidate: &Candidate, info: &Pkginfo) -> Vec<DecisionRow> {
    let mut recipes: Vec<gsa_qa::QaRecipe> = Vec::new();
    let mut recipe_id = String::new();
    // The committed `.SRCINFO` is the SECOND NAME AUTHORITY (rule 9) for
    // `stale-ignorepkg` whether or not the recipe was DISCOVERED: an
    // operator-named archive path's neighbour is still the recipe those
    // bytes claim to come from, and that is the only thing the check can
    // compare. `recipe_trusted` gates the PKGBUILD "is instrumented"
    // SHORTCUT (a scan bypass), never a read that only produces refusal
    // rows — gating this one let a direct `-U <archive>` slot an
    // undeclared name into IgnorePkg (round-2 audit, F-R2-B-01).
    if let Some(dir) = candidate.recipe_dir.as_deref() {
        recipe_id = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let srcinfo = dir.join(".SRCINFO");
        let content = match gsa_model::read::optional(&srcinfo) {
            Ok(None) => None,
            Ok(Some(content)) => Some(content),
            Err(error) => return vec![qa_unreadable(info, &error)],
        };
        if let Some(content) = content {
            match gsa_recipe::parse_srcinfo_rows(&content, &srcinfo.to_string_lossy()) {
                Ok(rows) => recipes.push(gsa_qa::QaRecipe {
                    id: recipe_id.clone(),
                    dir: dir.to_path_buf(),
                    rows,
                }),
                Err(error) => {
                    return vec![qa_unreadable(
                        info,
                        &format!(
                            "cannot parse the committed metadata {}: {error}",
                            srcinfo.display()
                        ),
                    )]
                }
            }
        }
    }
    let archives = vec![gsa_qa::QaArchive {
        recipe_id,
        path: candidate.archive.clone(),
        pkginfo: Some(info.clone()),
    }];
    let input = gsa_qa::QaInput {
        recipes: &recipes,
        targets: &[],
        archives: &archives,
        // The install-refusing stale-ignorepkg check needs only archive and
        // recipe metadata. Installed evidence belongs to report-only checks.
        installed: &[],
        exclusions: &[],
    };
    gsa_qa::gate::install_refusals(&input)
}

/// A committed-metadata read the QA gate could not perform: the gate cannot
/// verify what it cannot read, so the row is a refusal of the documented
/// discovery-damage class (§E.3 `discover-failed`), never a silent pass.
fn qa_unreadable(info: &Pkginfo, error: &str) -> DecisionRow {
    row(
        &info.pkgname,
        Decision::Refuse,
        format!("discover-failed {error}"),
    )
}

fn plan(candidates: &[Candidate], ctx: &DecisionContext, db: &LocalDb) -> Result<Plan, String> {
    let exclusions = resolve_exclusions(ctx, candidates)?;
    // The ABI subsystem's installed-ELF view over the same parsed DB (one
    // conversion per plan — the drift/link/pinner terms all read it).
    let view = abi_view(db);
    // In-run repair targets collected across candidates (rule 25(d)).
    let mut plan_repairs: Vec<(String, String)> = Vec::new();
    // `--with` archives the ABI gate needed (see `Plan::with_used`).
    let mut with_used: Vec<String> = Vec::new();
    // Out-of-tree names a refusal stands on (see `Plan::stranded`).
    let mut stranded: Vec<(String, String)> = Vec::new();
    // The moves those refusals stand on (see `Plan::moved`).
    let mut moved: Vec<gsa_abi::Drift> = Vec::new();
    // §J.4's install-time gate source: the hash-bound binpkg index (one
    // load per plan; a real run always names its state root). No root → no
    // rows to consult → the gate stands down (never a silent pass of a row
    // it could read).
    let index = match &ctx.state_dir {
        Some(state_dir) => {
            let root = gsa_state::StateRoot::open(state_dir).map_err(|e| e.to_string())?;
            Some(gsa_state::BinpkgIndex::load(&root).map_err(|e| e.to_string())?)
        }
        None => None,
    };

    // Empty candidate list (§B.6, §E.3): a refusal under `-S` (checked), a
    // `noop empty-list` under `-Ua` (force). Subject `-` because there is no
    // candidate the row could name.
    if candidates.is_empty() {
        let decision = match ctx.empty_list {
            EmptyListPolicy::Refuse => Decision::Refuse,
            EmptyListPolicy::Noop => Decision::Noop,
        };
        return Ok(Plan {
            plan_rows: vec![row("-", decision, "empty-list")],
            candidates: Vec::new(),
            repairs: Vec::new(),
            with_used: Vec::new(),
            stranded: Vec::new(),
            moved: Vec::new(),
            transaction: Vec::new(),
        });
    }

    // Parse every candidate once (rule 20: one read, one decision).
    let parsed: Vec<Option<Pkginfo>> = candidates
        .iter()
        .map(|c| read_pkginfo(&c.archive).ok())
        .collect();
    // pacman refuses one transaction carrying the same package twice
    // ("duplicate target"), so naming one archive path twice — or two paths
    // holding the same package — made the plan say `install ok` and the run
    // fail rc 4 (blind-review finding, 2026-11-11). Collapse by what pacman
    // identifies a package by: `.PKGINFO`'s PKGNAME + version — never the
    // pkgbase, which a split recipe's outputs share (collapsing on it
    // dropped every second output). The FIRST spelling wins; an unreadable
    // `.PKGINFO` is never collapsed (its own refusal owes a row).
    let mut kept: Vec<usize> = Vec::new();
    let mut seen: Vec<(String, String)> = Vec::new();
    for (index, info) in parsed.iter().enumerate() {
        if let Some(info) = info {
            let key = (info.pkgname.clone(), info.version.clone());
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
        }
        kept.push(index);
    }
    let collapsed: Vec<Candidate> = kept.iter().map(|&i| candidates[i].clone()).collect();
    let parsed: Vec<Option<Pkginfo>> = kept.iter().map(|&i| parsed[i].clone()).collect();
    let candidates: &[Candidate] = if kept.len() == candidates.len() {
        candidates
    } else {
        &collapsed
    };
    // Resolve `.SRCINFO` names and park membership BEFORE computing
    // `tx_names` / `ShippedBytes` (`F-INS-06`, `F-INS-08`): `tx_names` is
    // built from `.PKGINFO` alone and parked candidates are excluded, so
    // neither a neighbour `.SRCINFO` nor a parked candidate can pollute
    // `in_tx` or shipped-byte resolution.
    struct Meta<'a> {
        src_err: Option<String>,
        name_chain: Vec<String>,
        subject: String,
        parked_reason: Option<String>,
        candidate: &'a Candidate,
        pkginfo: Option<Pkginfo>,
    }
    let mut metas: Vec<Meta<'_>> = Vec::with_capacity(candidates.len());
    for (idx, candidate) in candidates.iter().enumerate() {
        let pkginfo = parsed[idx].clone();
        let mut name_chain: Vec<String> = Vec::new();
        if let Some(info) = &pkginfo {
            name_chain.push(info.pkgbase.clone());
            name_chain.push(info.pkgname.clone());
        }
        // The committed `.SRCINFO` is read as a NAME AUTHORITY for every
        // candidate that sits beside one (rule 9's second authority), the
        // direct `-U <archive>` case included: `recipe_trusted` says only
        // that the neighbour PKGBUILD's "instrumented" declaration may skip
        // the payload scan, which is a different question from which names
        // this archive's recipe declares (round-2 audit, F-R2-B-01).
        let src_err = match recipe_srcinfo_names(candidate.recipe_dir.as_deref()) {
            Ok(src_names) => {
                for name in src_names {
                    if !name_chain.contains(&name) {
                        name_chain.push(name);
                    }
                }
                None
            }
            Err(error) => Some(error),
        };
        let subject = name_chain
            .first()
            .cloned()
            .unwrap_or_else(|| "-".to_string());
        let parked_reason = if src_err.is_none() {
            ctx.parks
                .iter()
                .find(|(name, _)| name_chain.iter().any(|n| n == name))
                .map(|(_, reason)| reason.clone())
        } else {
            None
        };
        metas.push(Meta {
            src_err,
            name_chain,
            subject,
            parked_reason,
            candidate,
            pkginfo,
        });
    }

    // The transaction set: every non-parked candidate this plan would install
    // — the coverage side of the ABI gate (`F-INS-08`).
    let tx_names: Vec<String> = metas
        .iter()
        .filter(|m| m.src_err.is_none() && m.parked_reason.is_none())
        .filter_map(|m| m.pkginfo.as_ref())
        .map(|p| p.pkgname.clone())
        .collect();
    // Shipped bytes of the non-parked set (`F-INS-08`): only non-parked,
    // gate-1-surviving candidates supply bytes at transaction time.
    let archives: Vec<&Path> = metas
        .iter()
        .filter(|m| m.src_err.is_none() && m.parked_reason.is_none() && m.pkginfo.is_some())
        .map(|m| m.candidate.archive.as_path())
        .collect();
    let transaction: Vec<std::path::PathBuf> = archives.iter().map(|a| a.to_path_buf()).collect();
    let shipped_members = archives
        .iter()
        .map(|archive| gates::shipped_members(archive))
        .collect::<Result<Vec<_>, _>>()?;
    let shipped = gates::ShippedBytes::from_members(shipped_members.iter());
    let mut with_members = std::collections::BTreeMap::new();
    let mut with_dynamic = std::collections::BTreeMap::new();

    let mut plans: Vec<CandidatePlan> = Vec::new();
    for meta in metas {
        let candidate = meta.candidate;
        let pkginfo = meta.pkginfo;
        let name_chain = meta.name_chain;
        let subject = meta.subject;

        // A broken trusted metadata read must refuse (`F-INS-06`).
        if let Some(error) = meta.src_err {
            plans.push(CandidatePlan {
                candidate: candidate.clone(),
                pkginfo,
                rows: vec![row(
                    &subject,
                    Decision::Refuse,
                    format!("discover-failed {error}"),
                )],
            });
            continue;
        }

        // Parked subjects stand down before anything else: never probed,
        // never installed (§E.3 `parked`).
        if let Some(reason) = meta.parked_reason {
            plans.push(CandidatePlan {
                candidate: candidate.clone(),
                pkginfo,
                rows: vec![row(&subject, Decision::Parked, reason)],
            });
            continue;
        }

        // §J.4: an archive whose bytes disagree with its binpkg index row is
        // index-invalid — it never installs (`-Md` reports/repairs it). A
        // row that exists binds its bytes (hash+size from one read at
        // index-write time); an archive with no row is the unregistered
        // explicit-path case and stands down.
        if let Some(index) = &index {
            if let Some(index_row) = index.find_archive(&candidate.archive) {
                let verification = gsa_state::verify_row(index_row);
                if !verification.agrees() {
                    plans.push(CandidatePlan {
                        candidate: candidate.clone(),
                        pkginfo,
                        rows: vec![row(
                            &subject,
                            Decision::Refuse,
                            format!("index-invalid {}", candidate.archive.display()),
                        )],
                    });
                    continue;
                }
            }
        }

        // Rule 25(h): an unreadable `.PKGINFO` is never PROBED — and rule 71
        // says an unreadable file is not an absent one, so it is never a
        // clean SKIP either. `skip unreadable-pkginfo` settled the row as
        // success (rc 0) while nothing installed: a damaged archive read as a
        // healthy run, and the same bytes reached through a recipe REFUSED
        // (blind review, 2026-11-11). Names from the second authority only
        // name the subject; they do not change what the bytes are.
        let Some(info) = pkginfo else {
            let rows = if name_chain.is_empty() {
                vec![row(
                    "-",
                    Decision::Refuse,
                    format!("discover-failed {}", candidate.archive.display()),
                )]
            } else {
                vec![row(
                    &subject,
                    Decision::Refuse,
                    format!("unreadable-pkginfo {}", candidate.archive.display()),
                )]
            };
            plans.push(CandidatePlan {
                candidate: candidate.clone(),
                pkginfo: None,
                rows,
            });
            continue;
        };

        let mut rows: Vec<DecisionRow> = Vec::new();
        let archive = candidate.archive.display().to_string();

        // PGO payload gate (both flag spellings; strict content scan, never
        // shell). Fires BEFORE the ABI gate and the force branch.
        //
        // The cheap gate is the RECIPE's declaration — but a direct archive
        // path (`gsa -U /path/x.pkg.tar.zst`) has no recipe to read, and
        // skipping the payload scan there installed an instrumented archive
        // the same engine refused by name (2026-11-11 blind review). When the
        // recipe is not knowable, the PAYLOAD is the authority: scan it.
        let recipe_known = candidate.recipe_trusted
            && candidate
                .recipe_dir
                .as_deref()
                .map(|dir| dir.join("PKGBUILD").is_file())
                .unwrap_or(false);
        let pgo_scan = if !recipe_known {
            true
        } else {
            match gates::pgo_instrumented_recipe(candidate.recipe_dir.as_deref()) {
                Ok(flag) => flag,
                Err(error) => {
                    rows.push(row(
                        &info.pkgbase,
                        Decision::Refuse,
                        format!("pgo-unreadable {archive} ({error})"),
                    ));
                    plans.push(CandidatePlan {
                        candidate: candidate.clone(),
                        pkginfo: Some(info),
                        rows,
                    });
                    continue;
                }
            }
        };
        if pgo_scan {
            match gsa_recipe::pkginfo::pgo_hits(&candidate.archive) {
                Err(_) => {
                    rows.push(row(
                        &info.pkgbase,
                        Decision::Refuse,
                        format!("pgo-unreadable {archive}"),
                    ));
                }
                Ok(hits) => {
                    for hit in &hits {
                        rows.push(row(
                            &info.pkgbase,
                            Decision::Refuse,
                            format!("pgo-hit {archive} {hit}"),
                        ));
                    }
                    if !hits.is_empty() {
                        rows.push(row(
                            &info.pkgbase,
                            Decision::Refuse,
                            format!("pgo-instrumented {archive}"),
                        ));
                    }
                }
            }
            if !rows.is_empty() {
                plans.push(CandidatePlan {
                    candidate: candidate.clone(),
                    pkginfo: Some(info),
                    rows,
                });
                continue;
            }
        }

        // ABI/provide gate — a bare `*.so` provide that disappears or
        // version-moves vs the installed provides of the same pkgname (or
        // its stock→house counterpart). Runs BEFORE the force branch: force
        // bypasses the same-version skip, never this gate.
        let mut drift = gsa_abi::provide_drift(&info.pkgname, &info.provides, &view);
        // Shipped-SONAME truth on top of the declared provides (rule 25(c)):
        // a recipe with no `provides=` still moves `libfoo.so.1` →
        // `libfoo.so.2`, and the gate used to stand down silently while a
        // live consumer broke (2026-11-11 blind review). An archive whose
        // payload cannot be walked is a `discover-failed`-class damage: the
        // read fails closed through the same `?` the NEEDED probe uses.
        let dynamic = gsa_recipe::pkginfo::members_with_dynamic(&candidate.archive)
            .map_err(|e| format!("cannot read {}: {e}", candidate.archive.display()))?;
        let shipped_sonames: Vec<String> = dynamic
            .iter()
            .filter_map(|(_, soname, _)| soname.clone())
            .collect();
        for extra in gsa_abi::soname_drift(&info.pkgname, &shipped_sonames, &view) {
            if !drift.iter().any(|d| d.name == extra.name) {
                drift.push(extra);
            }
        }
        // Rule 71 for the installed VIEW: an entry this read could not
        // establish is not an absent one, and the gate above decided on that
        // view — an unreadable entry hid an installed consumer, the gate
        // found nothing to break, and the install went through rc 0 with the
        // link dangling (blind review, 2026-11-11). The fence fires only when
        // this archive actually moves or ships a soname: a plain install on a
        // host with one damaged DB entry is unaffected.
        let moves_sonames = !drift.is_empty()
            || !shipped_sonames.is_empty()
            || info
                .provides
                .iter()
                .any(|p| p.starts_with('=') || p.contains(".so"));
        if moves_sonames && !db.unreadable.is_empty() {
            rows.push(row(
                &info.pkgbase,
                Decision::Refuse,
                format!(
                    "abi-installed-view-unreadable {} entries ({})",
                    db.unreadable.len(),
                    db.unreadable.first().map(String::as_str).unwrap_or("-")
                ),
            ));
            plans.push(CandidatePlan {
                candidate: candidate.clone(),
                pkginfo: Some(info),
                rows,
            });
            continue;
        }
        // Rule 25(d) in-run repair targets for THIS provider (consumers the
        // run rebuilds later) — folded into the install row's open REASON
        // (§E.3 gap-G1) only when the move lands (the row is `install`).
        let mut repairs: Vec<String> = Vec::new();
        if !drift.is_empty() {
            // The ABI subsystem computes the gate outcome (contract §E.3's
            // frozen shapes — conditional on coverage); this seam only folds
            // it into its one plan. `--with` names are transaction
            // membership alongside this plan's own archives (§E.3 2026-11-20
            // amendment): an out-of-tree consumer of the moved soname has no
            // other coverage class.
            let with_names: Vec<String> = ctx.with.iter().map(|w| w.member().to_string()).collect();
            let gate = gsa_abi::abi_refusal_rows(
                &info.pkgbase,
                &archive,
                &drift,
                &view,
                &gsa_abi::Coverage {
                    tx_names: &tx_names,
                    with_names: &with_names,
                    later_installs: &ctx.later_installs,
                    recipe_of_name: &ctx.recipe_of_name,
                    workspace: &ctx.workspace_names,
                },
            );
            if !gate.rows.is_empty() {
                for name in &gate.stranded {
                    let pair = (info.pkgbase.clone(), name.clone());
                    if !stranded.contains(&pair) {
                        stranded.push(pair);
                    }
                }
                for d in &drift {
                    if !moved.contains(d) {
                        moved.push(d.clone());
                    }
                }
                rows.extend(gate.rows);
                plans.push(CandidatePlan {
                    candidate: candidate.clone(),
                    pkginfo: Some(info),
                    rows,
                });
                continue;
            }
            // The coverage the gate just granted is only real if these
            // archives transact — and only legal if their own bytes fit the
            // post-transaction system. Membership is never an assertion.
            let used: Vec<&WithArchive> = ctx
                .with
                .iter()
                .filter(|w| gate.with_members.iter().any(|n| w.member() == n))
                .collect();
            if !used.is_empty() {
                for with in &used {
                    if let std::collections::btree_map::Entry::Vacant(entry) =
                        with_members.entry(with.archive.as_path())
                    {
                        entry.insert(gates::shipped_members(&with.archive)?);
                    }
                }
                let shipped_all = gates::ShippedBytes::from_members(
                    shipped_members.iter().chain(
                        used.iter()
                            .map(|with| &with_members[with.archive.as_path()]),
                    ),
                );
                for with in &used {
                    let archive_path = with.archive.display();
                    let member_dynamic = match with_dynamic.entry(with.archive.as_path()) {
                        std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                        std::collections::btree_map::Entry::Vacant(entry) => {
                            entry.insert(gates::probe_with_members(&with.archive)?)
                        }
                    };
                    for miss in gates::with_unresolved_from_members(
                        with,
                        &drift,
                        &shipped_all,
                        db,
                        &exclusions,
                        member_dynamic,
                    ) {
                        rows.push(row(
                            &info.pkgbase,
                            Decision::Refuse,
                            format!(
                                "with-unresolved {archive_path} {} {}",
                                miss.member, miss.soname
                            ),
                        ));
                    }
                    for dep in gates::with_old_pins(with, &drift) {
                        rows.push(row(
                            &info.pkgbase,
                            Decision::Refuse,
                            format!("with-unresolved {archive_path} pin {dep}"),
                        ));
                    }
                }
                if !rows.is_empty() {
                    plans.push(CandidatePlan {
                        candidate: candidate.clone(),
                        pkginfo: Some(info),
                        rows,
                    });
                    continue;
                }
                for with in used {
                    if !with_used.contains(&with.pkginfo.pkgname) {
                        with_used.push(with.pkginfo.pkgname.clone());
                    }
                }
            }
            repairs = gate.repairs;
        }

        // Package-internal NEEDED probe (run #53 wall): the archive's own
        // ELF members must resolve via the transaction's provides/bytes or
        // the installed DB's provides/owned files.
        let misses = gates::needed_misses(&dynamic, &info.provides, &shipped, db, &exclusions);
        for miss in &misses {
            rows.push(row(
                &info.pkgbase,
                Decision::Refuse,
                format!("needed {} {} {}", archive, miss.member, miss.soname),
            ));
        }
        if !rows.is_empty() {
            plans.push(CandidatePlan {
                candidate: candidate.clone(),
                pkginfo: Some(info),
                rows,
            });
            continue;
        }

        // QA gate (contract §E.4): the registry's install-refusing checks
        // emit `refuse <keyword> …` rows in THIS seam (never a second one;
        // rule 20). Runs BEFORE the force branch — force bypasses the
        // same-version skip, never a gate.
        let qa_rows = qa_refusals(candidate, &info);
        if !qa_rows.is_empty() {
            rows.extend(qa_rows);
            plans.push(CandidatePlan {
                candidate: candidate.clone(),
                pkginfo: Some(info),
                rows,
            });
            continue;
        }

        // Branch: force installs everything that survived the gates; checked
        // applies the same-version already-current skip (rule 11) — except
        // for a computed ABI-wave member, whose skip is suppressed so the
        // wave lands wholly (docs/plans/plan-native-pm.md §4.5).
        let wave_heal = ctx
            .wave_heal
            .iter()
            .any(|n| name_chain.iter().any(|c| c == n));
        // The provider's identity for `repair <consumer> <provider-id>`
        // detail (§E.3 gap-G1): the recipe id beside the archive, else the
        // pkgbase.
        let provider_id = candidate
            .recipe_dir
            .as_deref()
            .and_then(|dir| dir.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| info.pkgbase.clone());
        let repair_detail = |reason: &str| -> String {
            let mut out = reason.to_string();
            for consumer in &repairs {
                out.push_str(&format!(" repair {consumer} {provider_id}"));
            }
            out
        };
        let rows = if ctx.mode == DecideMode::Force || wave_heal {
            vec![row(&info.pkgbase, Decision::Install, repair_detail("ok"))]
        } else {
            match already_current(&info, &candidate.archive, db) {
                Some(reason) => vec![row(&info.pkgbase, Decision::Skip, reason)],
                None => vec![row(&info.pkgbase, Decision::Install, repair_detail("ok"))],
            }
        };
        // Markers stage only for providers this plan actually installs.
        if rows.iter().any(|r| r.decision == Decision::Install) {
            for consumer in &repairs {
                plan_repairs.push((consumer.clone(), provider_id.clone()));
            }
        }
        plans.push(CandidatePlan {
            candidate: candidate.clone(),
            pkginfo: Some(info),
            rows,
        });
    }

    Ok(Plan {
        // A `--with` name a step did not need is not a row: the CLI announces
        // every resolved member once when it resolves them, and `with_used`
        // is per transaction (a later provider may still need the same
        // archive). A per-step `with-unused` row would repeat once per
        // package and say nothing about the run.
        plan_rows: Vec::new(),
        candidates: plans,
        repairs: plan_repairs,
        with_used,
        stranded,
        moved,
        transaction,
    })
}

/// The IgnorePkg rollback computation (rule 9's complement): what one step's
/// registration must un-register when its `pacman -U` did not succeed. Only
/// names THIS registration added (`added`) for install-bearing archives are
/// undone — a failed pacman transaction installs nothing — while a name a
/// skip-only (already-current) archive also protects stays registered: it IS
/// installed, and that protection is rule 9's whole point. Names already in
/// the closure before this step are never touched.
///
/// The `-U` path reuses this computation unchanged: its `keep_names` also
/// carries the names of archives whose staged wave LANDED (a landed wave IS
/// installed), so a multi-wave partial success keeps exactly its landed
/// registrations.
pub fn rollback_registration_names(
    added: &[String],
    install_names: &[String],
    keep_names: &[String],
) -> Vec<String> {
    added
        .iter()
        .filter(|name| install_names.contains(name) && !keep_names.contains(name))
        .cloned()
        .collect()
}

/// One `-S` install step's answer: the decision rows, what the transaction
/// did (`None` when nothing transacted — all rows `skip`/`parked` — or when a
/// `refuse` row aborted the run in the refusal class before any pacman call,
/// rule 25(h)), and the step's [`announcement`]s.
#[derive(Clone, Debug)]
pub struct BuiltInstall {
    pub rows: Vec<DecisionRow>,
    pub txn: Option<TxnOutcome>,
    /// One announcement per archive this step decided about, naming the
    /// decision, the package, its version and the archive — the answer to
    /// "did this run touch `/usr`, and with which bytes?".
    pub announcements: Vec<gsa_model::ArchiveAnnouncement>,
}

/// The announcement one decided archive owes (R2-maya-7): a RENDERING of its
/// decision row beside the archive's own `.PKGINFO` identity, never a second
/// decision (§E.1). An `-S` run's run-record rows are build rows
/// (`build-install`), so without this a transaction and a stand-down reach the
/// operator as the same silence while `pacman` rewrites `/usr`.
pub fn announcement(
    row: &DecisionRow,
    info: Option<&Pkginfo>,
    archive: Option<&Path>,
) -> gsa_model::ArchiveAnnouncement {
    gsa_model::ArchiveAnnouncement {
        decision: row.decision,
        pkgname: info
            .map(|i| i.pkgname.clone())
            .unwrap_or_else(|| row.subject.clone()),
        version: info
            .map(|i| i.version.clone())
            .unwrap_or_else(|| "-".to_string()),
        archive: archive
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "-".to_string()),
        // `ok` is the vocabulary's "nothing further to say" — every other
        // reason is the evidence that makes the decision auditable.
        detail: if row.reason == "ok" {
            String::new()
        } else {
            row.reason.clone()
        },
    }
}

/// One `-S` install step: decide, then (on a plan without `refuse`) register
/// the accepted names and run the one `pacman -U` transaction.
pub fn install_built_package(recipe_dir: &Path, run: &InstallRun) -> Result<BuiltInstall, String> {
    install_built_package_with_terminal(recipe_dir, run, None)
}

/// An optional handoff enables live pacman output after transaction prechecks.
pub fn install_built_package_with_terminal(
    recipe_dir: &Path,
    run: &InstallRun,
    handoff: Option<&mut dyn FnMut()>,
) -> Result<BuiltInstall, String> {
    // THIS PACKAGE WAS JUST BUILT: the archive the lane wrote is the newest
    // file, and the version-ranked chooser is what let a stale
    // higher-version archive lying in the recipe directory hijack the install
    // (a build of 1.3 installed 9.9 — blind-review finding, 2026-11-11).
    // Newest-mtime is the same rank the post-build registration uses, so the
    // installed archive and the recorded instance are the same bytes.
    let mut discovered = discover_recipe_ranked(recipe_dir, Rank::Mtime)?;

    // Discovery damage owns the plan: a shrunken set is never installed
    // silently (rule 11; fish `install_plan`'s `_GSA_DISCOVER_REFUSALS`).
    // ZERO archives is the EMPTY-LIST class, never a shrunken set: the
    // expectation that makes `missing` non-empty must not relabel "nothing
    // was built" as "part of the set is missing" (2026-11-11 blind review:
    // a recipe with no archive reported `partial-set … p1`).
    if !discovered.candidates.is_empty() && !discovered.missing.is_empty() {
        return Ok(BuiltInstall {
            rows: vec![row(
                "-",
                Decision::Refuse,
                format!(
                    "partial-set {} {}",
                    discovered.recipe_dir.display(),
                    discovered.missing.join(" ")
                ),
            )],
            txn: None,
            announcements: Vec::new(),
        });
    }
    if discovered.mixed_versions {
        return Ok(BuiltInstall {
            rows: vec![row(
                "-",
                Decision::Refuse,
                format!(
                    "partial-set {} mixed-versions",
                    discovered.recipe_dir.display()
                ),
            )],
            txn: None,
            announcements: Vec::new(),
        });
    }
    if !discovered.unreadable.is_empty() {
        let rows = discovered
            .unreadable
            .iter()
            .map(|(path, error)| {
                row(
                    "-",
                    Decision::Refuse,
                    format!("unreadable-pkginfo {} ({error})", path.display()),
                )
            })
            .collect();
        return Ok(BuiltInstall {
            rows,
            txn: None,
            announcements: Vec::new(),
        });
    }

    if let Some(outputs) = &run.outputs {
        let mut selected = Vec::new();
        let mut actual = std::collections::BTreeSet::new();
        for candidate in discovered.candidates {
            let info = read_pkginfo(&candidate.archive).map_err(|error| error.to_string())?;
            if outputs.contains(&info.pkgname) {
                actual.insert(info.pkgname);
                selected.push(candidate);
            }
        }
        if &actual != outputs {
            return Err(format!(
                "{}: missing planned outputs {}",
                run.recipe_id,
                outputs
                    .difference(&actual)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" ")
            ));
        }
        discovered.candidates = selected;
    }

    let ctx = DecisionContext {
        mode: run.mode,
        empty_list: match run.mode {
            DecideMode::Checked => EmptyListPolicy::Refuse,
            DecideMode::Force => EmptyListPolicy::Noop,
        },
        later_installs: run.later_installs.clone(),
        recipe_of_name: run.recipe_of_name.clone(),
        workspace_names: run.workspace_names.iter().cloned().collect(),
        parks: Vec::new(),
        abi_exclusions: None,
        wave_heal: Vec::new(),
        state_dir: Some(run.state_dir.clone()),
        with: run.with.clone(),
    };
    let db_root = localdb::pacman_db_root_for(run.conf.as_deref())?;
    let db = LocalDb::load(&db_root)?;
    let plan = plan(&discovered.candidates, &ctx, &db)?;
    let mut rows = plan.rows();
    if plan.refused() {
        // §E.3 2026-11-20 amendment: a refusal standing on out-of-tree
        // consumers names the repo upgrade each of them has, so the heal is
        // discoverable from the refusal itself (`-S … --with <names>`). The
        // rows are ADVISORY and run only when a refusal is already owed; a
        // repo read that fails simply adds nothing.
        if !plan.stranded.is_empty() {
            // The hint must ask the SAME question `--with` asks, so it runs
            // the plan's own exclusions and the exact archive set this plan
            // judged (a parked or unreadable sibling's bytes are not
            // transaction members — §E.3).
            let exclusions = resolve_exclusions(&ctx, &discovered.candidates)?;
            let archives: Vec<&Path> = plan
                .transaction
                .iter()
                .map(|archive| archive.as_path())
                .collect();
            let upgrades = gates::stock_upgrades(
                &plan.stranded,
                &plan.moved,
                &db,
                run.conf.as_deref(),
                &exclusions,
                &archives,
            );
            if !upgrades.is_empty() {
                let mut names: Vec<&str> = Vec::new();
                for upgrade in &upgrades {
                    // The note states the fact in the operator's words,
                    // because a step's refusal rows collapse to the FIRST
                    // reason in the record (`install_step`): the repair must
                    // not ride a row nobody renders.
                    let hint = upgrade.hint;
                    match hint {
                        gates::StockHint::Verified => {
                            gsa_model::diagnostic::note(&format!("stock upgrade available: {} {} -> {} (cached; --with {} adds it to this transaction)",
                                upgrade.name, upgrade.installed, upgrade.repo, upgrade.name
                            ));
                            let reason = format!(
                                "abi-stock-upgrade {} {} {}",
                                upgrade.name, upgrade.installed, upgrade.repo
                            );
                            for (subject, name) in &plan.stranded {
                                if name == &upgrade.name {
                                    rows.push(row(subject, Decision::Refuse, reason.clone()));
                                }
                            }
                        }
                        // The version moved but the bytes would not be
                        // accepted: `--with` would refuse this archive
                        // (`with-unresolved`), so the note states the fact
                        // without promising the member. Advising a `--with`
                        // the gate rejects is the one thing the hint may
                        // never do.
                        gates::StockHint::CachedUnfit => gsa_model::diagnostic::note(&format!("stock upgrade available: {} {} -> {} (the cached archive does not fit this transaction — --with would refuse it)",
                            upgrade.name, upgrade.installed, upgrade.repo
                        )),
                        // Nothing cached: `--with` downloads and verifies.
                        gates::StockHint::Absent => gsa_model::diagnostic::note(&format!("stock upgrade available: {} {} -> {} (not cached; --with {} downloads and verifies it)",
                            upgrade.name, upgrade.installed, upgrade.repo, upgrade.name
                        )),
                    }
                    // Only a name `--with` can actually transact is offered:
                    // a cached-but-unfit archive would be refused.
                    if hint != gates::StockHint::CachedUnfit
                        && !names.contains(&upgrade.name.as_str())
                    {
                        names.push(upgrade.name.as_str());
                    }
                }
                if !names.is_empty() {
                    gsa_model::diagnostic::note(&format!(
                        "transact the stock upgrades with --with {}",
                        names.join(" ")
                    ));
                }
            }
        }
        return Ok(BuiltInstall {
            rows,
            txn: None,
            announcements: Vec::new(),
        });
    }

    // The step's announcements (R2-maya-7): one line per decided archive, in
    // plan order — a RENDERING of the rows above, computed once here so the
    // supervisor only emits them (§E.1: never a second decision). A refusing
    // plan never transacts, so its refusal already reaches the operator as
    // the run's own failure/refusal rows; only a plan that stood or went to
    // `pacman` owes the "did this touch /usr?" answer this adds.
    let mut announcements: Vec<gsa_model::ArchiveAnnouncement> = plan
        .candidates
        .iter()
        .flat_map(|group| {
            group
                .rows
                .iter()
                .filter(|r| matches!(r.decision, Decision::Install | Decision::Skip))
                .map(move |r| {
                    announcement(
                        r,
                        group.pkginfo.as_ref(),
                        Some(group.candidate.archive.as_path()),
                    )
                })
        })
        .collect();
    // The `--with` members this transaction carries get the same "did this
    // touch /usr, and with which bytes?" answer as the built archives
    // (§E.1): they install bytes the run did not build, so silence here
    // would be the one unaccounted write.
    for with in &run.with {
        if plan.with_used.contains(&with.pkginfo.pkgname) {
            announcements.push(gsa_model::ArchiveAnnouncement {
                decision: Decision::Install,
                pkgname: with.pkginfo.pkgname.clone(),
                version: with.pkginfo.version.clone(),
                archive: with.archive.display().to_string(),
                detail: "with".to_string(),
            });
        }
    }

    // Rule 9: every ACCEPTED archive (install AND skip rows) has its
    // pkgbase+pkgname registered before anything can install it. Parked
    // subjects are not accepted.
    let accepted: Vec<&CandidatePlan> = plan
        .candidates
        .iter()
        .filter(|group| {
            !group.rows.is_empty()
                && group
                    .rows
                    .iter()
                    .all(|r| matches!(r.decision, Decision::Install | Decision::Skip))
        })
        .collect();
    // The registration's write set, kept for the failed-transaction rollback
    // (rule 9's complement): (conf, added, install-bearing names,
    // already-current names).
    let mut registered: Option<(PathBuf, Vec<String>, Vec<String>, Vec<String>)> = None;
    if run.register_ignorepkg {
        if !accepted.is_empty() {
            let conf = run
                .conf
                .clone()
                .unwrap_or_else(|| PathBuf::from("/etc/pacman.conf"));
            let mut names: Vec<String> = Vec::new();
            // The transaction-role partition the failed-transaction rollback
            // (below) needs: install-bearing archives vs already-current
            // skips.
            let mut install_names: Vec<String> = Vec::new();
            let mut keep_names: Vec<String> = Vec::new();
            for group in &accepted {
                // Attribute each filtered output to its own transaction role.
                // Its base may name a different, even unselected, package.
                let established = if run.outputs.is_some() {
                    let info = group
                        .pkginfo
                        .as_ref()
                        .ok_or("missing selected output metadata")?;
                    vec![info.pkgname.clone()]
                } else {
                    names_for_archive(
                        group.pkginfo.as_ref(),
                        group.candidate.recipe_dir.as_deref(),
                    )?
                };
                let installs = group.rows.iter().any(|r| r.decision == Decision::Install);
                for name in established {
                    if !names.contains(&name) {
                        names.push(name.clone());
                    }
                    let bucket = if installs {
                        &mut install_names
                    } else {
                        &mut keep_names
                    };
                    if !bucket.contains(&name) {
                        bucket.push(name);
                    }
                }
            }
            names.sort();
            let subject = format!("{} name(s) from {} archive(s)", names.len(), accepted.len());
            let report = register_ignorepkg(&conf, &subject, &names, &db_root)?;
            // The registration's exact write set: the only names the
            // rollback below may ever un-register.
            registered = Some((conf, report.added, install_names, keep_names));
        }
    } else if !accepted.is_empty() {
        gsa_model::diagnostic::warning(&format!("IgnorePkg registration skipped (--no-register-ignorepkg) — {} archive name(s) were NOT added to the pacman.conf closure",
            accepted.len()
        ));
    }

    let mut install_archives: Vec<PathBuf> = plan
        .candidates
        .iter()
        .filter(|group| group.rows.iter().any(|r| r.decision == Decision::Install))
        .map(|group| group.candidate.archive.clone())
        .collect();
    let mut ownership = managed::capture(
        &db_root,
        install_archives
            .iter()
            .filter(|_| run.register_ignorepkg)
            .map(|archive| (archive, Some(run.recipe_id.clone()))),
    );
    if let Ok(incoming) = &mut ownership {
        managed::attach_snapshot_commit(incoming, recipe_dir);
        managed::attach_origin(incoming, run.origin.as_ref());
    }
    // The `--with` archives the ABI gate needed ride the SAME invocation
    // (§E.3 2026-11-20 amendment): stock consumers of a moved soname have
    // no other coverage class, and a second `pacman -U` would leave a dead
    // binary between the two.
    for with in &run.with {
        if plan.with_used.contains(&with.pkginfo.pkgname) {
            install_archives.push(with.archive.clone());
        }
    }
    if install_archives.is_empty() {
        return Ok(BuiltInstall {
            rows,
            txn: None,
            announcements,
        });
    }
    // Rule 25(d): the provider's install stages the consumers'
    // forced-rebuild markers via the transaction itself (§E.3 gap-G1).
    let mut settled = None;
    let outcome = exec::execute_txn_with_terminal(
        &TxnRequest {
            state_dir: run.state_dir.clone(),
            conf: run.conf.clone(),
            archives: install_archives,
            pacman_args: run.pacman_args.clone(),
            repairs: plan.repairs.clone(),
            ownership: Some((run.run_id.clone(), ownership)),
        },
        handoff,
        &mut settled,
    );
    // Rule 9's complement: the before-ordering stands, but a transaction that
    // did not succeed must never leave names registered that it never
    // installed (a failed `pacman -U` installs nothing — the transaction is
    // atomic), or future `-Syu` silently skips them forever. Roll back this
    // registration's install-bearing additions; a hard crash between the
    // registration and this point is the known residual — the dated pre-image
    // backup (`<conf>.bak-YYYYMMDD`) is the manual recovery.
    if outcome != TxnOutcome::Ok {
        if let Some((conf, added, install_names, keep_names)) = &registered {
            let rollback = rollback_registration_names(added, install_names, keep_names);
            if !rollback.is_empty() {
                match register::prune_ignorepkg(
                    conf,
                    "rollback: the install transaction did not succeed",
                    &rollback,
                    &db_root,
                ) {
                    Ok(pruned) => gsa_model::diagnostic::note(&format!("rolled back IgnorePkg registration of {} name(s) never installed ({})",
                        pruned.removed.len(),
                        pruned.removed.join(", ")
                    )),
                    Err(error) => gsa_model::diagnostic::warning(&format!("IgnorePkg rollback failed in {} ({error}) — {} stay registered although the transaction did not install them (pre-image backup: {}.bak-<YYYYMMDD>)",
                        conf.display(),
                        rollback.join(", "),
                        conf.display()
                    )),
                }
            }
        }
    }
    // The installed-ABI record (plan §4.1): every archive this step
    // INSTALLED records its `:=` subscriptions — what its DT_NEEDED linked
    // at build time, against the providers' recorded tokens. A recording
    // failure is loud but never aborts a landed transaction: the wave
    // planner fails toward whole-closure on missing records (never under).
    if outcome == TxnOutcome::Ok {
        let mut recorder = None;
        for group in &plan.candidates {
            if !group.rows.iter().any(|r| r.decision == Decision::Install) {
                continue;
            }
            let recipe_id = group
                .candidate
                .recipe_dir
                .as_deref()
                .and_then(|d| d.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| info_name(group));
            // The in-run repair contract (rule 25(d)): the marked recipe's
            // own install consumes its forced-rebuild marker — only what
            // actually installed clears it, so a skipped build, a refused
            // plan or a failed transaction leaves the marker pending (fish
            // `repair_markers_clear`). Without this the read side would make
            // a marked recipe rebuild forever. The consume reads the SAME
            // canonical key the marker staged (§E.3 gap-G1 `<consumer-id>`)
            // — never a second key space (that is the pkgname/id leak).
            let marker_key = group
                .pkginfo
                .as_ref()
                .map(|info| repair_marker_key(&run.recipe_of_name, &info.pkgname))
                .unwrap_or_else(|| recipe_id.clone());
            consume_repair_marker(&run.state_dir, &marker_key);
            let Some(info) = group.pkginfo.as_ref() else {
                continue;
            };
            let recorded = recorder
                .get_or_insert_with(|| {
                    SubscriptionRecorder::load_with_db(&run.state_dir, &db_root, settled.take())
                })
                .as_mut()
                .map_err(|error| error.clone())
                .and_then(|recorder| {
                    recorder.record(&recipe_id, &info.version, &group.candidate.archive)
                });
            if let Err(error) = recorded {
                gsa_model::diagnostic::note(&format!("subscription record failed for {recipe_id}: {error} (wave planning will fail toward whole-closure)"
                ));
            }
        }
    }
    Ok(BuiltInstall {
        rows,
        txn: Some(outcome),
        announcements,
    })
}

/// The pkgname fallback for a consumer identity without a recipe dir.
fn info_name(group: &CandidatePlan) -> String {
    group
        .pkginfo
        .as_ref()
        .map(|i| i.pkgname.clone())
        .unwrap_or_else(|| "-".to_string())
}

/// Fresh installed-ABI evidence shared by the subscription records of one
/// settled batch. Provider identity and token come from the newest registered
/// binpkg row, or from the installed provider's surface when no token was
/// registered (the fail-toward rule in plan §4.1 / contract §J.1).
pub struct SubscriptionRecorder {
    state_root: PathBuf,
    db_root: PathBuf,
    settled: Option<LocalDb>,
    view: Option<Result<gsa_abi::InstalledView, String>>,
    index: gsa_state::BinpkgIndex,
}

impl SubscriptionRecorder {
    pub fn load(state_root: &Path, db_root: &Path) -> Result<Self, String> {
        Self::load_with_db(state_root, db_root, None)
    }

    fn load_with_db(
        state_root: &Path,
        db_root: &Path,
        settled: Option<LocalDb>,
    ) -> Result<Self, String> {
        let state = gsa_state::StateRoot::open(state_root).map_err(|e| e.to_string())?;
        let index = gsa_state::BinpkgIndex::load(&state).map_err(|e| e.to_string())?;
        Ok(Self {
            state_root: state_root.to_path_buf(),
            db_root: db_root.to_path_buf(),
            settled,
            view: None,
            index,
        })
    }

    /// Evidence is present when this batch needed an installed provider.
    pub fn installed_view(&self) -> Option<&gsa_abi::InstalledView> {
        self.view.as_ref()?.as_ref().ok()
    }

    pub fn record(
        &mut self,
        consumer: &str,
        version: &str,
        consumer_archive: &Path,
    ) -> Result<Vec<gsa_abi::Subscription>, String> {
        let needs = gsa_abi::subscription_needs(consumer_archive)?;
        if needs.is_empty() {
            return Ok(Vec::new());
        }
        let view = self
            .view
            .get_or_insert_with(|| {
                self.settled
                    .take()
                    .map(Ok)
                    .unwrap_or_else(|| LocalDb::load_paths(&self.db_root))
                    .map(LocalDb::into_abi_view)
            })
            .as_ref()
            .map_err(Clone::clone)?;
        let resolve = |pkg: &gsa_abi::InstalledPkg| -> Option<(String, String)> {
            let newest = self
                .index
                .rows
                .iter()
                .filter(|row| row.pkgnames.iter().any(|n| n == &pkg.name))
                .max_by_key(|row| row.instance);
            if let Some(row) = newest {
                if row.abi_token != gsa_abi::NO_TOKEN {
                    return Some((row.recipe_id.clone(), row.abi_token.clone()));
                }
            }
            let token = gsa_abi::token_for_installed(pkg, view, None);
            Some((pkg.name.clone(), token.effective))
        };
        gsa_abi::record_install(&self.state_root, consumer, version, &needs, view, &resolve)
    }
}

/// The transaction-side inputs of one `-S`/`-U` run (contract §B.4/§B.6).
#[derive(Clone, Debug)]
pub struct InstallRun {
    pub origin: Option<managed::RecipeOrigin>,
    pub outputs: Option<std::collections::BTreeSet<String>>,
    pub run_id: String,
    pub recipe_id: String,
    pub mode: DecideMode,
    /// State root (the transaction mutex lives under `<state>/locks/`).
    pub state_dir: PathBuf,
    /// Target pacman.conf (`--config`), used for IgnorePkg registration and
    /// passed to the `pacman -U` subprocess.
    pub conf: Option<PathBuf>,
    /// Trailing `-- <pacman args…>` forwarded verbatim to the transaction
    /// (today's `-ia --overwrite '*'` idiom), before the archive list.
    pub pacman_args: Vec<String>,
    /// False under `--no-register-ignorepkg` (the skip is loud).
    pub register_ignorepkg: bool,
    /// In-run repair coverage (rule 25(d)) — RECIPE IDS strictly after the
    /// provider in run order (order truth, see
    /// [`DecisionContext::later_installs`]).
    pub later_installs: Vec<String>,
    /// Workspace output name → owning recipe id (rule 25(d), §E.3 gap-G1):
    /// the canonical forced-rebuild-marker key map — see
    /// [`DecisionContext::recipe_of_name`].
    pub recipe_of_name: std::collections::BTreeMap<String, String>,
    /// Workspace recipe OUTPUT names (`pkgbase` + `pkgname`s of every
    /// committed recipe) — the ABI gate's workspace/out-of-tree class split.
    pub workspace_names: Vec<String>,
    /// Repo archives the operator put in THIS transaction (`--with`, issue
    /// #6): stock consumers of a moved soname join the provider's single
    /// `pacman -U` or the refusal stands. They are never built and never
    /// candidates; their names are transaction membership (§E.3), and the
    /// bytes are verified here before they may cover anything.
    pub with: Vec<WithArchive>,
}

/// One `--with` archive: a repo package the engine installs but never
/// builds. Its `.PKGINFO` is the authority for the names it contributes to
/// the transaction; its bytes are verified by [`gates::with_unresolved`],
/// so membership is never a bare assertion.
#[derive(Clone, Debug)]
pub struct WithArchive {
    pub archive: PathBuf,
    pub pkginfo: gsa_recipe::pkginfo::Pkginfo,
}

impl WithArchive {
    /// Read the archive's own `.PKGINFO` (rule 71: an unreadable archive is
    /// a refusal, never an empty member set).
    pub fn load(archive: &Path) -> Result<WithArchive, String> {
        let pkginfo = gsa_recipe::pkginfo::read_pkginfo(archive)
            .map_err(|e| format!("cannot read {}: {e}", archive.display()))?;
        Ok(WithArchive {
            archive: archive.to_path_buf(),
            pkginfo,
        })
    }

    /// The installed name this archive puts in the transaction: the one
    /// `pkgname` it carries. Its `pkgbase` is NOT one of them — `pacman -U`
    /// installs this archive alone, so a split sibling's `pkgbase` alias
    /// would grant coverage for a package the transaction never touches
    /// (round-3 review 2026-11-20).
    pub fn member(&self) -> &str {
        &self.pkginfo.pkgname
    }
}

/// Render the seam's stdout rows (§E.2) — one row per line.
pub fn render_rows(rows: &[DecisionRow]) -> String {
    let mut out = String::new();
    for row in rows {
        out.push_str(&row.render());
        out.push('\n');
    }
    out
}

/// The seam's rc contract (§E.5): 0 = plan with no `refuse` row, 1 = the
/// plan contains at least one `refuse` row. (2 is the caller's usage class.)
pub fn rows_rc(rows: &[DecisionRow]) -> i32 {
    if rows
        .iter()
        .any(|r| r.decision == gsa_model::Decision::Refuse)
    {
        1
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// The name expectation without committed `.SRCINFO` is the PKGBUILD's
    /// own declaration (split arrays included), else the directory name —
    /// never "no expectation", which claimed a whole shared PKGDEST.
    #[test]
    fn declared_names_reads_the_pkgbuild_then_the_directory() {
        let root = std::env::temp_dir().join(format!(
            "gsa-install-declared-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let scalar = root.join("scalar-recipe");
        std::fs::create_dir_all(&scalar).unwrap();
        std::fs::write(scalar.join("PKGBUILD"), "pkgname=widget\npkgver=1\n").unwrap();
        assert_eq!(declared_names(&scalar).unwrap(), names(&["widget"]));

        let split = root.join("split-recipe");
        std::fs::create_dir_all(&split).unwrap();
        std::fs::write(
            split.join("PKGBUILD"),
            "pkgbase=qt-thing\npkgname=('qt-thing' \"qt-thing-tools\")\n",
        )
        .unwrap();
        assert_eq!(
            declared_names(&split).unwrap(),
            names(&["qt-thing", "qt-thing-tools"])
        );

        // No PKGBUILD at all: the directory's name is the only truth left,
        // and it is never empty (an empty expectation is the bug).
        let bare = root.join("bare-recipe");
        std::fs::create_dir_all(&bare).unwrap();
        assert_eq!(declared_names(&bare).unwrap(), names(&["bare-recipe"]));

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn rollback_unregisters_only_this_steps_added_uninstalled_names() {
        // Plain case: everything the step added for its install-bearing
        // archive goes back when the transaction does not succeed.
        assert_eq!(
            rollback_registration_names(
                &names(&["foo", "foo-docs"]),
                &names(&["foo", "foo-docs"]),
                &[]
            ),
            names(&["foo", "foo-docs"])
        );
        // A name already in the closure before this step (not in `added`) is
        // never touched.
        assert_eq!(
            rollback_registration_names(&names(&["foo-docs"]), &names(&["foo", "foo-docs"]), &[]),
            names(&["foo-docs"])
        );
        // Split package: the skip-only sibling IS installed — its names stay
        // registered, including the pkgbase shared with the failed output.
        assert_eq!(
            rollback_registration_names(
                &names(&["z", "z-sub1", "z-sub2"]),
                &names(&["z", "z-sub1"]),
                &names(&["z", "z-sub2"]),
            ),
            names(&["z-sub1"])
        );
        // Skip-only step (already-current names): nothing transacted, so
        // nothing rolls back.
        assert_eq!(
            rollback_registration_names(&names(&["bar"]), &[], &names(&["bar"])),
            Vec::<String>::new()
        );
    }

    #[test]
    fn an_announcement_names_the_decision_the_package_and_the_archive() {
        // R2-maya-7: the announcement is the RENDERING of a decision row
        // beside the archive's own identity, so "did this touch /usr, and
        // with which bytes?" never depends on the reader knowing that `ok`
        // means "transacted" and `skipped-current` means "stood down".
        let info = Pkginfo {
            pkgbase: "maya-probe".to_string(),
            pkgname: "maya-probe".to_string(),
            version: "0:0.1-1".to_string(),
            provides: Vec::new(),
            depends: Vec::new(),
            arch: "any".to_string(),
        };
        let archive = Path::new("/pkgs/maya-probe-0.1-1-any.pkg.tar.zst");
        let installed = announcement(
            &row("maya-probe", Decision::Install, "ok"),
            Some(&info),
            Some(archive),
        );
        assert_eq!(
            installed.describe(),
            "install maya-probe 0:0.1-1 /pkgs/maya-probe-0.1-1-any.pkg.tar.zst"
        );
        // `ok` is "nothing further to say": the detail stays empty rather
        // than echoing a key that carries no evidence.
        assert!(installed.detail.is_empty());

        // A stand-down says so, and keeps the evidence that made it one.
        let skipped = announcement(
            &row("maya-probe", Decision::Skip, "already-current 0:0.1-1"),
            Some(&info),
            Some(archive),
        );
        assert_eq!(
            skipped.describe(),
            "skip maya-probe 0:0.1-1 /pkgs/maya-probe-0.1-1-any.pkg.tar.zst (already-current 0:0.1-1)"
        );
        assert_ne!(installed.describe(), skipped.describe());

        // An unreadable `.PKGINFO` names the SUBJECT rather than inventing a
        // version, and a caller with no archive names `-` (the §H.3 empty
        // marker) instead of a blank field.
        let unknown = announcement(&row("maya-probe", Decision::Install, "ok"), None, None);
        assert_eq!(unknown.pkgname, "maya-probe");
        assert_eq!(unknown.version, "-");
        assert_eq!(unknown.archive, "-");
    }
}
