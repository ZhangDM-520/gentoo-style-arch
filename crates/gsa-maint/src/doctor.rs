//! The doctor (`gsa -Md`, contract §B.7): runtime-state reconciliation over
//! the side-car and the state root — log ownership, stale lane/run
//! artifacts, the pacman local-DB health report, binpkg index
//! `sha256+size` consistency, side-car rows with no pacman counterpart.
//! Default reports; `--fix` applies the NAMED repairs and nothing else
//! (deliverable fence: side-car self-healing only — reindex from archives,
//! prune orphans; never `/usr`, never `/var/lib/pacman`).

use std::path::{Path, PathBuf};

use gsa_state::{prune_instance, reindex_archives, verify_row, BinpkgIndex, IndexRow, Match};

use crate::{hygiene, MaintCtx, Row};

/// What one doctor pass found. The report renders it; the fix consumes it.
#[derive(Default)]
pub struct Findings {
    pub wrong_owner: Vec<Row>,
    pub stale: Vec<(PathBuf, &'static str)>,
    /// The pacman local-DB health line's reason (report-only either way).
    pub local_db: String,
    pub mismatch: Vec<(IndexRow, String)>,
    pub orphan_rows: Vec<IndexRow>,
    /// Orphan archives attributed to their recipe (the reindexable class —
    /// every `orphan-archive` row `--fix` can clear).
    pub orphan_archives: Vec<(String, PathBuf)>,
    pub no_pacman: Vec<(String, String)>,
    /// True when the installed view was readable (the no-pacman family only
    /// means something then).
    pub installed_known: bool,
    /// The build-cache layout could not be resolved: the live-home half of
    /// the orphan scan is missing, and `--fix` refuses to run (the engine's
    /// ONE layout error policy — never a silent home switch).
    pub layout_error: Option<String>,
    /// The binpkg index could not be read: no row in it can be trusted, so
    /// the index families stand down as a NAMED refusal of their own — never
    /// as an empty index that makes every archive look like an orphan.
    pub index_error: Option<String>,
    /// Lines of a side-car store that could not be used at all. Tolerable
    /// corruption was the STORE's finding and stayed invisible here, so a
    /// torn index row disabled `-Q` (a hard refusal) while `-Md` called the
    /// state clean and its `--fix` plan never named it (R2-vera-3).
    pub corrupt_rows: Vec<gsa_state::CorruptLine>,
    /// A side-car store that could not be READ at all (`<store>`, message) —
    /// rule 71: an unreadable file is not an absent one, so this is a finding
    /// of its own, never an empty store. Only the index refuses the repair
    /// (`index_error`: no row of it can be trusted); the run history and the
    /// kv store disable their own readers, which is a finding the diagnosis
    /// owns but no repair touches.
    pub store_errors: Vec<(String, String)>,
    /// The §K.3 run lock: its state and the holder diagnosis. A HELD lock is
    /// normal while a run is in flight and only a lock recorded by no live
    /// `gsa` process is a finding — but the state belongs in the doctor
    /// either way, because `--stale-lock-check` is a hidden seam (§D.1) and
    /// a person with no seam roster had nothing that described the lock a
    /// refused run named (R2-vera-8).
    pub run_lock: gsa_sched::lock::RunLockState,
    /// The run lock's path, for the row's remedy.
    pub run_lock_path: PathBuf,
    /// `SRCDEST` mirrors that exist but are not usable git repositories.
    ///
    /// A bare mirror whose `refs/` was removed answers "not a git
    /// repository" to every question, so the source is unbuildable AND
    /// unpinnable and no other doctor family mentions it (2026-11-15: 208 of
    /// 505 host mirrors, and `-Md`'s 1403 findings named none of them).
    pub mirrors: Vec<(PathBuf, String)>,
}

/// Every roster `SRCDEST` mirror that exists but is not a usable repository.
///
/// The roster decides WHAT to look at, never a directory listing: the source
/// cache also holds extracted tarball trees and Mercurial checkouts
/// (`texmf-dist`, `tlpkg`, `nspr`'s `.hg` on the 2026-11-15 host), and a
/// naive scan reported those as "unusable mirrors" — a false positive that
/// also leaked the HOST cache into every fixture (found by the fixture's
/// clean-root arm).
///
/// A name is a candidate only when it is BOTH a roster VCS source name and
/// carries the bare-repository shape (`HEAD` + `objects/`). The shape test is
/// what keeps a swept mirror in scope: it keeps both. The git probe then
/// decides usable-vs-unusable, and is never run for a non-mirror.
fn unusable_mirrors(ctx: &MaintCtx<'_>) -> Vec<(PathBuf, String)> {
    let Some(srcdest) = gsa_model::config::resolve_srcdest() else {
        return Vec::new();
    };
    let mut names: Vec<String> = Vec::new();
    for record in ctx.graph.records() {
        let Some(meta) = ctx.db.get(record.id.as_str()) else {
            continue;
        };
        // ONE mirror-name derivation, shared with the snapshot pass and the
        // build gate: a second copy of makepkg's `get_filename` rule drifts.
        // `meta.sources()` is `.SRCINFO`'s EVALUATED array, so a recipe whose
        // `source` is built from variables is still covered — the doctor
        // spawns no shell per recipe.
        for source in meta.sources() {
            if let Some(name) = gsa_recipe::sync::git_mirror_name_of(&source) {
                if Path::new(&name).file_name() == Some(name.as_ref()) && !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    names.sort();
    let mut out = Vec::new();
    for name in names {
        let path = srcdest.join(&name);
        if path.is_symlink() || !looks_like_bare_mirror(&path) {
            continue;
        }
        if let gsa_model::mirror::MirrorState::Unusable { detail } =
            gsa_model::mirror::mirror_state(&path)
        {
            out.push((path, detail));
        }
    }
    out
}

/// The bare-repository shape, independent of whether git can read it.
///
/// `HEAD` plus `objects/` is what a swept mirror keeps and an extracted
/// tarball never has, so the shape is the admission test and `HEAD` alone is
/// not (a directory holding a file literally named `HEAD` is not a mirror).
fn looks_like_bare_mirror(path: &Path) -> bool {
    path.is_dir() && path.join("HEAD").is_file() && path.join("objects").is_dir()
}

/// The output-name truth filter of the orphan scan: the makepkg archive
/// name shape (`.pkg.tar.<compression>`, `zst` today). The same filter for
/// both homes.
fn is_archive_name(path: &Path) -> bool {
    path.file_name()
        .map(|n| n.to_string_lossy().contains(".pkg.tar."))
        .unwrap_or(false)
        && path.extension().and_then(|e| e.to_str()) == Some("zst")
}

/// Gather every doctor family in one read-only pass.
pub fn findings(ctx: &MaintCtx<'_>) -> Findings {
    let mut out = Findings::default();
    out.run_lock = gsa_sched::lock::run_lock_state(ctx.state.path());
    out.run_lock_path = gsa_sched::lock::run_lock_path(ctx.state.path());
    out.mirrors = unusable_mirrors(ctx);
    out.wrong_owner = hygiene::ownership_rows(ctx.state.path());
    out.stale = hygiene::stale_artifacts(ctx.state.path(), ctx.workspace());
    let loaded_db = match gsa_install::LocalDb::load(&gsa_install::localdb::pacman_db_root()) {
        Ok(db) => {
            out.installed_known = true;
            out.local_db = format!("ok packages={}", db.packages().len());
            Some(db)
        }
        Err(error) => {
            out.local_db = format!("unreadable {error}");
            None
        }
    };

    // The index is REQUIRED: `unwrap_or(empty)` made an unreadable index
    // report every archive as an orphan (and `--fix` would then reindex it
    // under an invented id). Tolerable corruption INSIDE the fold (`corrupt`
    // rows) is the store's own finding and stays; an I/O failure is not a
    // finding about any package — it is a failed read of the evidence.
    match BinpkgIndex::load(ctx.state) {
        Ok(index) => {
            out.corrupt_rows.extend(index.corrupt.iter().cloned());
            index_findings(ctx, &mut out, &index, loaded_db.as_ref())
        }
        Err(error) => out.index_error = Some(format!("cannot read the binpkg index: {error}")),
    }
    // The other two stores: the same rule, one place. A corrupt row in the run
    // history or the kv store disables a reader exactly as a corrupt index row
    // does, so the doctor names it beside its siblings instead of reporting a
    // clean state over a store nothing can read. An UNREADABLE store is a
    // finding of its own too (rule 71) — dropping it made the arm that reports
    // an unreadable index report silence for its two siblings.
    let side_cars: [(
        &str,
        Result<Vec<gsa_state::CorruptLine>, gsa_state::StateError>,
    ); 2] = [
        (
            "runs",
            gsa_state::RunHistory::read(ctx.state).map(|(_rows, corrupt)| corrupt),
        ),
        (
            "kv",
            gsa_state::Kv::list(ctx.state).map(|(_pairs, corrupt)| corrupt),
        ),
    ];
    for (store, read) in side_cars {
        match read {
            Ok(corrupt) => out.corrupt_rows.extend(corrupt),
            Err(error) => out.store_errors.push((
                store.to_string(),
                format!("{store} store is unreadable: {error}"),
            )),
        }
    }
    out
}

/// The index-derived families: `sha256`+`size` mismatches, orphan rows, and
/// the two-home orphan-archive scan. Split out because an unreadable index
/// yields no row about any package at all.
fn index_findings(
    ctx: &MaintCtx<'_>,
    out: &mut Findings,
    index: &BinpkgIndex,
    local_db: Option<&gsa_install::LocalDb>,
) {
    for row in &index.rows {
        let verification = verify_row(row);
        if matches!(
            (verification.hash, verification.size),
            (Match::Missing, Match::Missing)
        ) {
            out.orphan_rows.push(row.clone());
            continue;
        }
        if !verification.agrees() {
            let detail = if matches!(verification.hash, Match::Unreadable)
                || matches!(verification.size, Match::Unreadable)
            {
                verification
                    .error
                    .unwrap_or_else(|| "unreadable archive".to_string())
            } else {
                let hash = match verification.hash {
                    Match::Agree => "agree",
                    Match::Disagree => "disagree",
                    Match::Missing => "unrecorded",
                    Match::Unreadable => "unreadable",
                };
                let size = match verification.size {
                    Match::Agree => "agree",
                    Match::Disagree => "disagree",
                    Match::Missing => "unrecorded",
                    Match::Unreadable => "unreadable",
                };
                format!("hash={hash} size={size}")
            };
            out.mismatch.push((row.clone(), detail));
        }
        if let Some(db) = local_db {
            let mut counterpart = db.get(&row.pkgbase).is_some();
            for name in &row.pkgnames {
                counterpart = counterpart || db.get(name).is_some();
            }
            if !counterpart {
                out.no_pacman
                    .push((row.pkgbase.clone(), row.version.clone()));
            }
        }
    }

    // Orphan archives: the TWO homes archives live in (post-W4a). The
    // recipe-dir half (§J.2's legacy home) is exclusive to its recipe and
    // keeps its name-shape filter and dir attribution; the shared PKGDEST
    // half is walked once and gated by rule 11's truth filter (the index
    // row's recipe_id first, else the archive's own `.PKGINFO` names
    // against the committed declared-name universe) — a shared PKGDEST can
    // never hand over another recipe's archive. The orphan family is
    // deliberately the REINDEXABLE class: an entry no recipe can be proven
    // to own is simply not any recipe's orphan (and never reindexed under a
    // wrong id), exactly as a non-archive beside a recipe was never one.
    for (id, dir) in ctx.recipe_dirs() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !is_archive_name(&path) {
                continue;
            }
            if index.find_archive(&path).is_none() {
                out.orphan_archives.push((id.clone(), path));
            }
        }
    }
    match gsa_model::config::build_layout_for_run() {
        Ok(layout) => {
            if !ctx.metadata_available() {
                return;
            }
            let declared = ctx.declared_names();
            let Ok(entries) = std::fs::read_dir(&layout.pkgdest) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if !is_archive_name(&path) {
                    continue;
                }
                if index.find_archive(&path).is_some() {
                    continue;
                }
                if let Some(id) = crate::archive_owner(index, &declared, &path) {
                    out.orphan_archives.push((id, path));
                }
            }
        }
        Err(error) => out.layout_error = Some(error),
    }
}

/// State and indexed archives remain checkable without recipe declarations.
fn coverage(ctx: &MaintCtx<'_>) -> Vec<Row> {
    if ctx.metadata_available() {
        return Vec::new();
    }
    vec![Row::new(
        "recipes",
        "incomplete",
        "metadata unavailable — skipped mirror checks and orphan archive discovery",
    )]
}

/// `-Md` default: the report. Rows: `doctor report <N> finding(s)` (or
/// `doctor clean`) plus one row per finding. Report-only — findings never
/// change rc (§E.4).
pub fn report(ctx: &MaintCtx<'_>) -> Vec<Row> {
    let found = findings(ctx);
    let mut rows = coverage(ctx);
    rows.extend(found.wrong_owner.clone());
    for (path, class) in &found.stale {
        rows.push(Row::new(
            path.display().to_string(),
            "stale-artifact",
            class.to_string(),
        ));
    }
    rows.push(Row::new("local-db", "health", &found.local_db));
    // The run lock's state, always stated (a healthy root says so), so the
    // doctor answers "what is holding a run out?" without a hidden seam.
    // Only a held-by-no-live-gsa lock counts as a finding — a live holder is
    // the normal state of a busy root and must never inflate the count.
    // The subject is one field (`run-lock:<path>`, the corrupt-row family's
    // shape) so a reader splitting the row sees the action where it expects
    // it — a space here put the path in the action's position.
    let (run_lock_action, run_lock_reason) = found.run_lock.row(&found.run_lock_path);
    rows.push(Row::new(
        format!("run-lock:{}", found.run_lock_path.display()),
        run_lock_action,
        run_lock_reason,
    ));
    for (row, detail) in &found.mismatch {
        rows.push(Row::new(
            row.archive.display().to_string(),
            "index-mismatch",
            detail,
        ));
    }
    for row in &found.orphan_rows {
        rows.push(Row::new(
            row.archive.display().to_string(),
            "orphan-row",
            format!("archive-gone {} instance={}", row.recipe_id, row.instance),
        ));
    }
    for (id, path) in &found.orphan_archives {
        rows.push(Row::new(
            path.display().to_string(),
            "orphan-archive",
            format!("no-index-row {id}"),
        ));
    }
    if let Some(error) = &found.layout_error {
        rows.push(Row::new("build-layout", "failed", error.clone()));
    }
    if let Some(error) = &found.index_error {
        rows.push(Row::new("binpkg-index", "failed", error.clone()));
    }
    for (store, error) in &found.store_errors {
        rows.push(Row::new(store.clone(), "failed", error.clone()));
    }
    // The corrupt-row family: one row per unusable line, in the store's own
    // vocabulary (`corrupt-row <store> <name> line <n>: <detail>`), so the
    // doctor names exactly what `-Q`/`-Qb` refuse over and `--local-db-check`
    // reports. The remedy rides the same row when one exists (only an
    // unterminated final line has one), from `CorruptLine::remedy`.
    for line in &found.corrupt_rows {
        let reason = match line.remedy() {
            Some(remedy) => format!("{}; {remedy}", line.detail_line()),
            None => line.detail_line(),
        };
        rows.push(Row::new(
            format!("{}:{}", line.store, line.line),
            "corrupt-row",
            reason,
        ));
    }
    if found.installed_known {
        for (base, version) in &found.no_pacman {
            rows.push(Row::new(
                base,
                "side-car-no-pacman",
                format!("version={version}"),
            ));
        }
    }
    for (path, detail) in &found.mirrors {
        rows.push(Row::new(
            format!("mirror:{}", path.display()),
            "unusable",
            detail,
        ));
    }
    // A "finding" is a problem. The `local-db health ok …` row is the
    // doctor's health statement, not a defect, so a healthy root reported
    // `1 finding(s)` beside its own `ok` row (2026-11-11 blind review).
    // The ONE statement rule: a `health` row whose reason starts with `ok`
    // is a statement about the root, every other row is a finding. The
    // run-lock row follows it (`health ok held — a live run`, or
    // `stale-run-lock …` when nothing live holds it).
    let findings = rows
        .iter()
        .filter(|row| row.action != "health" || !row.reason.starts_with("ok"))
        .count();
    let mut out = vec![if findings == 0 {
        Row::new("doctor", "clean", "")
    } else {
        Row::new("doctor", "report", format!("{findings} finding(s)"))
    }];
    out.append(&mut rows);
    out
}

/// What one `--fix` pass did.
pub struct FixOutcome {
    pub rows: Vec<Row>,
    /// Repair failures — a failed repair is the refusal class (rc 3).
    pub failed: usize,
}

/// `-Md --fix`: the named repairs only. `apply == false` is the dry-run
/// plan (present-tense actions, nothing touched).
///
/// - `prune-orphan-rows` — a binpkg index row whose archive is GONE is
///   tombstoned. A row whose archive exists is never pruned (the archive is
///   the row's referent).
/// - `reindex-orphans` — an archive in one of the two homes (the shared
///   PKGDEST or a recipe dir) with no row is re-indexed from its own
///   `.PKGINFO` + bytes (fail closed, no retention). The family is the
///   REINDEXABLE class only: a shared-PKGDEST entry no recipe can be
///   proven to own (rule 11) is not any recipe's orphan and is never
///   re-indexed under a wrong id.
/// - `prune-stale-artifacts` — the state root's dead temporaries (§K.3's
///   sweep class) are removed; packages-tree artifacts are kept and named
///   (a maintain repair never writes outside the state root).
///
/// Log ownership is report-only even here (§J.5: the root supervisor's
/// startup repair owns that remedy), and the pacman local DB is never
/// touched. The build-cache layout is the engine's ONE error policy: an
/// unusable layout is fatal for the repair (`Err`) — never a silent home
/// switch to repairing only what happens to be visible.
pub fn fix(ctx: &MaintCtx<'_>, apply: bool) -> Result<FixOutcome, String> {
    let found = findings(ctx);
    if let Some(error) = &found.layout_error {
        return Err(error.clone());
    }
    // Unreadable evidence refuses the repair: with no trustworthy index the
    // orphan families are unknown, and "repairing" would tombstone or
    // reindex against a fiction. `fix`'s exit class is the adapter's rc 3.
    if let Some(error) = &found.index_error {
        return Err(error.clone());
    }
    let mut rows = coverage(ctx);
    let mut failed = 0;

    for row in &found.orphan_rows {
        if !apply {
            rows.push(Row::new(
                row.archive.display().to_string(),
                "tombstone",
                format!("orphan-row {} instance={}", row.recipe_id, row.instance),
            ));
            continue;
        }
        let mut err = Vec::new();
        match prune_instance(ctx.state, &row.recipe_id, row.instance, &mut err) {
            Ok(true) => rows.push(Row::new(
                row.archive.display().to_string(),
                "tombstoned",
                format!("orphan-row {} instance={}", row.recipe_id, row.instance),
            )),
            Ok(false) => rows.push(crate::protect::keep_row(
                &row.archive.display().to_string(),
                "orphan-row already-tombstoned",
            )),
            Err(error) => {
                failed += 1;
                rows.push(Row::new(
                    row.archive.display().to_string(),
                    "failed",
                    format!("orphan-row cannot tombstone: {error}"),
                ));
            }
        }
    }

    // One reindex call per recipe keeps the instance numbering coherent.
    let mut by_recipe: Vec<(String, Vec<PathBuf>)> = Vec::new();
    for (id, path) in &found.orphan_archives {
        match by_recipe.iter_mut().find(|(r, _)| r == id) {
            Some((_, list)) => list.push(path.clone()),
            None => by_recipe.push((id.clone(), vec![path.clone()])),
        }
    }
    for (id, archives) in by_recipe {
        if !apply {
            for archive in &archives {
                rows.push(Row::new(
                    archive.display().to_string(),
                    "reindex",
                    format!("orphan-archive {id}"),
                ));
            }
            continue;
        }
        let mut err = Vec::new();
        // The declared `abi-rev=` override for this recipe (§J.4): the
        // reindex derives the same token registration would have written.
        let abi_rev = ctx
            .graph
            .index_of(&id)
            .and_then(|idx| gsa_abi::abi_rev_of(&ctx.graph.record(idx).tags));
        match reindex_archives(ctx.state, &id, &archives, abi_rev, &mut err) {
            Ok(added) => {
                for row in &added {
                    rows.push(Row::new(
                        row.archive.display().to_string(),
                        "reindexed",
                        format!("{id} instance={}", row.instance),
                    ));
                }
            }
            Err(error) => {
                failed += 1;
                for archive in &archives {
                    rows.push(Row::new(
                        archive.display().to_string(),
                        "failed",
                        format!("reindex refused: {error}"),
                    ));
                }
            }
        }
    }

    // A mirror that is a directory but not a repository is repaired by
    // restoring the one level git requires: every loose ref is already in
    // `packed-refs`, so nothing is lost and nothing is re-fetched. One
    // failure must not abort the others, so each is counted and reported.
    for (path, detail) in &found.mirrors {
        let shown = path.display().to_string();
        let refs = path.join("refs");
        match std::fs::symlink_metadata(&refs) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => {
                failed += 1;
                rows.push(Row::new(
                    shown,
                    "failed",
                    format!(
                        "refs-restore: refs already exists or cannot be inspected (was: {detail})"
                    ),
                ));
                continue;
            }
        }
        if !apply {
            rows.push(Row::new(shown, "repair", "refs-restore"));
            continue;
        }
        let result = gsa_model::privilege::build_command("mkdir")
            .arg("--")
            .arg(&refs)
            .status();
        let error = match result {
            Ok(status) if status.success() => match gsa_model::mirror::mirror_state(path) {
                gsa_model::mirror::MirrorState::Usable => None,
                other => Some(format!("mirror remains unusable: {other:?}")),
            },
            Ok(status) => Some(format!("mkdir exited {status}")),
            Err(error) => Some(error.to_string()),
        };
        if let Some(error) = error {
            failed += 1;
            rows.push(Row::new(
                shown,
                "failed",
                format!("refs-restore: {error} (was: {detail})"),
            ));
        } else {
            rows.push(Row::new(shown, "repaired", "refs-restored"));
        }
    }

    let hygiene_rows = hygiene::prune_stale_artifacts(ctx.state.path(), ctx.workspace(), apply);
    failed += hygiene_rows.iter().filter(|r| r.action == "failed").count();
    rows.extend(hygiene_rows);
    // A corrupt store line is a finding `--fix` must name and must NOT apply:
    // a `truncate -s 70%` store is textually identical to a torn tail, so the
    // engine hands the remedy to a human (round-3 audit, STD-R3-02) — but a
    // repair plan that omitted it left the defect `-Q` refuses over absent
    // from the one verb that repairs (R2-vera-3).
    for line in &found.corrupt_rows {
        let reason = match line.remedy() {
            Some(remedy) => format!("corrupt-row — human repair, {remedy}"),
            None => format!(
                "corrupt-row — human repair, inspect {} line {}",
                line.path, line.line
            ),
        };
        rows.push(crate::protect::keep_row(
            &format!("{}:{}", line.store, line.line),
            &reason,
        ));
    }
    for row in &found.wrong_owner {
        rows.push(crate::protect::keep_row(
            &row.subject,
            "wrong-owner — root repairs owners at startup (§J.5)",
        ));
    }
    Ok(FixOutcome { rows, failed })
}
