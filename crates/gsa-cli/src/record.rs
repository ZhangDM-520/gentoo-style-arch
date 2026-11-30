//! The dry-run run record: plan rows, outcome rows and the continuation,
//! built from one flag-rule table (contract §H).
//!
//! Phase 1 records are dry-run records: the plan section is the deliverable
//! (§B `--dry-run`), the outcome section records that nothing was dispatched
//! (`never-started dry-run` — an additive reason key, allowed without a
//! format bump), and the continuation restates the run to do for real.

use gsa_model::{
    Continuation, DecisionRow, OutcomeRow, PlanAction, PlanRow, RecipeId, RowStatus, RunRecord,
};

use crate::args::{Family, Invocation};
use crate::prepare::SyncClass;
use crate::select::Selection;

/// Emit the `format: 2` machine block AND persist the same record into the
/// side-car run history (contract §H.1's amendment): persistence is storage
/// of the one structure, never a fourth derivation. A dry-run record
/// mutates nothing (§B.8) — it renders but is never stored. A persistence
/// failure never changes the record or its rc (the record already reached
/// stdout), but it is loud and names the consequence: the run is missing
/// from `gsa -Mh` and from continuation lookup. Remedy: `--state-dir`
/// (§J.3).
pub fn emit_machine_record(
    out: &mut dyn std::io::Write,
    record: &RunRecord,
    state_dir: &std::path::Path,
    err: &mut dyn std::io::Write,
) {
    let _ = write!(out, "{}", record.render_machine());
    if record.dry_run {
        return;
    }
    let mut notes = Vec::new();
    let result = gsa_state::StateRoot::open(state_dir)
        .and_then(|root| gsa_state::RunHistory::append(&root, record, &mut notes));
    if !notes.is_empty() {
        let _ = err.write_all(&notes);
    }
    if let Err(error) = result {
        let _ = writeln!(
            err,
            "gsa: error: run history not persisted: {error} — this run is absent from 'gsa -Mh' and from continuation lookup (check --state-dir)"
        );
    }
}

/// The continuation flag-rule table's explicit not-mirrored vocabulary
/// (§H.2): prune strengths, one-shot actions, query/maintain verbs and
/// hidden seams are never replayed. Everything else a continuation may
/// carry is mirrored as an explicit flag (`--dry-run`, `--leaf`, `--skip`,
/// `--skip-built`, `--vcs-skip-tolerance`, `--no-sync`,
/// `--allow-broken-rustc`, `--fail-fast`, `--state-dir`, `--config`,
/// `--no-register-ignorepkg`, `--no-prefetch`, `--prefetch-ahead N`, and
/// the resolved `--lanes`/`--jobs`/`--intensity` values; the cluster letter
/// `c` is a prune strength and never mirrors, `f` mirrors). `-Sw` is
/// mirrorable on purpose: a fetch run's continuation reissues the fetch
/// action for its remaining packages (docs/adr/0004-prefetch-advisory.md).
///
/// This is a VOCABULARY, not a per-run roster (H3, 2026-10-28): a record's
/// `not-mirrored:` line lists only the run's OWN argv spellings the composed
/// `command:` does not restate — see [`not_mirrored_of`], which also fixes
/// the output order to this table's. `-Ss`/`-Si`/`-Sg` are retired (H7).
/// The update spellings are the exception (H9): `-Su`/`-Syu` mirror as
/// themselves — a `-Syu` continuation that downgraded to `-Su` would
/// silently drop the sync it recorded — so neither belongs here.
pub const NOT_MIRRORED: &[&str] = &[
    "-Q",
    "-Sl",
    "-Sy",
    "-Ua",
    "-Mc",
    "-Mcc",
    "-Mccc",
    "-Ma",
    "-Md",
    "-Mi",
    "-Ml",
    "-Mm",
    "-Ms",
    "-Mw",
    "-Mh",
    // The -M sub-flags (§B.7): one-shot action modifiers, never replayed.
    "--fix",
    "--refresh-ownership",
    "--prune",
    "--backfill",
    "--tail",
    "--keep",
    "--show",
    "--add",
    "--remove",
    "--noconfirm",
    crate::args::EXPORT_BUILD_HISTORY_FLAG,
    // Parse-deferred globals (§B.8) — absent from any live spelling, so a
    // continuation must never carry them either.
    "--quiet",
    "--verbose",
    // Output-mode globals (presentation only — a resume picks its own):
    // never replayed.
    "--machine",
    "--color",
    "--install-decide",
    "--lane-job",
    "--build-history-user",
    "--fetch-job",
    "--stale-lock-check",
    "--local-db-check",
    "--install-register",
    "--register-ignorepkg",
    "--qa-check",
];

/// The cluster spelling the continuation `command:` mirrors (§H.2): the
/// family, the `-Syu` sync-first `y` (H9 — a `-Syu` run's record must
/// restate the sync, never silently downgrade the spelling to `-Su`), the
/// one action letter, and the `f` cluster letter — the only modifier that
/// mirrors.
/// The continuation's command prefix (§H.2): a run that needed root is
/// replayed as root from the operator's shell, a read-only plan is not.
fn command_prefix(inv: &Invocation) -> &'static str {
    if inv.dry_run {
        "gsa "
    } else {
        "sudo gsa "
    }
}

pub fn mirror_verb(inv: &Invocation) -> String {
    let mut verb = String::from(inv.family.as_str());
    if inv.sync_first {
        verb.push('y');
    }
    if let Some(action) = inv.action {
        verb.push(action);
    }
    if inv.modifiers.contains(&'f') {
        verb.push('f');
    }
    verb
}

/// (§H.2, argv-scoped — H3) the tokens of THIS run's own argv that the
/// composed `command:` does not restate. Never a roster: a run that mirrors
/// everything it carried lists nothing.
///
/// 1. The run's cluster spelling minus the mirrored `f` letters (so `-Uaf`
///    lists `-Ua`, `-Scf` lists `-Sc`, `-Syuc` lists `-Syuc`): the prune
///    strength `c` and `-U`'s `a` never mirror.
/// 2. `--machine` when the run overrode the output mode (a resume picks its
///    own).
/// 3. Any parse-deferred global the run carried that is in [`NOT_MIRRORED`]
///    (`--quiet`, `--verbose`, a `-M` sub-flag, …).
///
/// The run's own cluster spelling comes first; every other item follows in
/// [`NOT_MIRRORED`] table order.
pub fn not_mirrored_of(inv: &Invocation) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let dropped: String = inv
        .modifiers
        .iter()
        .copied()
        .filter(|letter| *letter != 'f')
        .collect();
    if !dropped.is_empty() {
        let mut spelling = String::from(inv.family.as_str());
        if inv.sync_first {
            spelling.push('y');
        }
        if let Some(action) = inv.action {
            spelling.push(action);
        }
        spelling.push_str(&dropped);
        out.push(spelling);
    }
    for token in NOT_MIRRORED {
        if !token.starts_with("--") {
            // Cluster spellings are covered by the argv spelling above.
            continue;
        }
        let carried = if *token == "--machine" {
            inv.output_mode.is_some() || inv.deferred_flags.iter().any(|flag| flag == "--machine")
        } else if *token == "--color" {
            // Never deferred (every verb honours it), so presence is the
            // choice being non-default.
            inv.color != crate::style::ColorChoice::Auto
        } else {
            inv.deferred_flags.iter().any(|flag| flag == *token)
        };
        if carried && !out.iter().any(|item| item == *token) {
            out.push((*token).to_string());
        }
    }
    out
}

/// The run-record package id for a decision-row subject (contract §E.2 —
/// subjects are pkgbase strings, `-` for rows with no subject). A subject
/// [`RecipeId`] rejects is sanitized rather than dropped; the caller notes
/// the substitution (a record row is never lost).
pub fn subject_id(subject: &str) -> RecipeId {
    if let Ok(id) = RecipeId::new(subject) {
        return id;
    }
    let sanitized: String = subject
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let sanitized = if sanitized.is_empty() {
        "unnamed".to_string()
    } else {
        sanitized
    };
    RecipeId::new(sanitized)
        .unwrap_or_else(|_| RecipeId::new("unnamed").expect("'unnamed' is a valid id"))
}

/// The decision rows' second rendering (contract §E.1 — one decision, one
/// seam, three renderings): the run-record plan row for one decision row.
pub fn decision_plan_row(row: &DecisionRow) -> PlanRow {
    PlanRow {
        pkg: subject_id(&row.subject),
        action: row.clone().plan_action(),
        reason: row.reason.clone(),
    }
}

/// The process's run start (contract §H.2 amendment): captured ONCE at
/// dispatch, so a fetch or transaction record answers "when did this run
/// start" instead of stamping its finish time as both ends. A record built
/// outside a dispatched run (a unit test, a hidden seam) reads the clock.
static RUN_STARTED: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// Capture the run's start. The first call wins; a later call (a re-entry in
/// the same process) is a no-op.
pub fn mark_run_started() {
    let _ = RUN_STARTED.compare_exchange(
        0,
        gsa_model::epoch_now(),
        std::sync::atomic::Ordering::SeqCst,
        std::sync::atomic::Ordering::SeqCst,
    );
}

/// The captured run start, or the current clock when nothing dispatched.
pub fn run_started() -> i64 {
    match RUN_STARTED.load(std::sync::atomic::Ordering::SeqCst) {
        0 => gsa_model::epoch_now(),
        at => at,
    }
}

#[cfg(test)]
pub(crate) fn set_run_started_for_test(at: i64) {
    RUN_STARTED.store(at, std::sync::atomic::Ordering::SeqCst);
}

/// The selection half of a restated invocation (contract §H.2): the subjects
/// a replay must name, then the ranges the run carried.
///
/// ONE helper for every record builder. A per-builder copy is how a standalone
/// run printed the staged id instead of the path the operator gave (a replay
/// cannot resolve a workspace it never recreates), and how a range-restricted
/// run reprinted a bare target that re-expanded into the consumers the range
/// had excluded (external review, 2026-11-12).
///
/// A range indexes the LISTING, so it is replayed against the same selection:
/// with ranges in play the command restates the run's own targets rather than
/// the (possibly narrowed) `remaining:` rows, because re-indexing a shorter
/// list would pick a different package.
fn selection_argv(inv: &Invocation, subjects: &[RecipeId]) -> String {
    let mut out = String::new();
    if inv.standalone_tokens.is_empty() {
        if inv.ranges.is_empty() {
            for id in subjects {
                out.push(' ');
                out.push_str(id.as_str());
            }
        } else {
            for target in &inv.targets {
                out.push(' ');
                out.push_str(&shell_quote(target));
            }
        }
    } else {
        // Standalone: the user's paths, never the ids staging invented.
        for token in &inv.standalone_tokens {
            out.push(' ');
            out.push_str(&shell_quote(token));
        }
    }
    for range in &inv.ranges {
        out.push(' ');
        out.push_str(&shell_quote(range));
    }
    out
}

/// The mirrored flags of a continuation's `command:` line (contract §H.2) —
/// everything the run made real restated as explicit flags: the five
/// §B.8 sync/freshness/toolchain modifiers (`--skip`, `--skip-built`,
/// `--vcs-skip-tolerance N`, `--no-sync`, `--allow-broken-rustc`), `--fail-fast`,
/// `--state-dir`, `--config`, `--no-register-ignorepkg`, `--no-prefetch`,
/// `--prefetch-ahead` (mirrored when non-default, per the flag-rule table —
/// docs/adr/0004-prefetch-advisory.md), and the resolved
/// `--lanes`/`--jobs`/`--intensity` values.
/// The argv seams every RESTATED command must carry (contract §H.2): the
/// state root, the build root and the pacman config. A replay through the
/// continuation and a `-M` confirmation's paste-safe command both go through
/// this ONE list — a second list is how `gsa -Mcc --state-dir /custom`
/// printed a "paste-safe" command that pruned the DEFAULT root instead.
pub(crate) fn argv_seams(inv: &Invocation) -> String {
    let mut out = String::new();
    if let Some(dir) = &inv.state_dir {
        out.push_str(&format!(" --state-dir {}", shell_quote(dir)));
    }
    // The build root this run actually used (§J.2): a resume must not land in
    // a different cache because the prompt was answered once.
    if let Some(dir) = &inv.build_dir {
        out.push_str(&format!(" --build-dir {}", shell_quote(dir)));
    }
    if inv.no_build_dir_prompt {
        out.push_str(" --no-build-dir-prompt");
    }
    if let Some(conf) = &inv.config {
        out.push_str(&format!(" --config {}", shell_quote(conf)));
    }
    // `--with` members are the transaction's composition (§L.1): a replay
    // that drops them rebuilds the same provider and then REFUSES on the
    // stock consumer it was healing, so the continuation must carry them.
    for name in &inv.with {
        out.push_str(&format!(" --with {}", shell_quote(name)));
    }
    out
}

fn mirror_flags(inv: &Invocation, budget: Option<&gsa_sched::budget::Budget>) -> String {
    let mut out = String::new();
    if inv.skip {
        out.push_str(" --skip");
    }
    if inv.skip_built {
        out.push_str(" --skip-built");
    }
    if let Some(tolerance) = inv.vcs_skip_tolerance {
        out.push_str(&format!(" --vcs-skip-tolerance {tolerance}"));
    }
    if inv.no_sync {
        out.push_str(" --no-sync");
    }
    if inv.allow_broken_rustc {
        out.push_str(" --allow-broken-rustc");
    }
    // The compiler FAMILY is part of the build environment (§B.8): a resume
    // that drops it rebuilds under a different toolchain — and a different
    // toolchain identity — while claiming to be the same run (blind review,
    // 2026-11-11; this function's own doc already listed it as mirrored).
    if let Some(toolchain) = &inv.toolchain {
        out.push_str(&format!(" --toolchain {}", shell_quote(toolchain)));
    }
    if inv.fail_fast {
        out.push_str(" --fail-fast");
    }
    out.push_str(&argv_seams(inv));
    if inv.no_register_ignorepkg {
        out.push_str(" --no-register-ignorepkg");
    }
    // Prefetch knobs (owner decision 1): non-default values only — a
    // default-on prefetch run's continuation needs no flag.
    if inv.no_prefetch {
        out.push_str(" --no-prefetch");
    }
    if let Some(ahead) = &inv.prefetch_ahead {
        out.push_str(&format!(" --prefetch-ahead {}", shell_quote(ahead)));
    }
    if let Some(budget) = budget {
        out.push_str(&format!(" --lanes {}", budget.lanes));
        if budget
            .resources
            .is_some_and(|resources| resources.explicit_jobs.is_none())
        {
            out.push_str(" --jobs auto");
        } else {
            out.push_str(&format!(" --jobs {}", budget.normal_jobs));
        }
        out.push_str(&format!(" --intensity {}", budget.intensity));
    }
    out
}

/// POSIX-shell quoting for a path pasted back into a continuation
/// `command:` (contract §H.2 restates the invocation as something
/// replayable): an already-safe token stays bare so the common case reads
/// exactly as the user typed it; anything else is single-quoted, with each
/// embedded `'` closed-quoted. A newline or carriage return never reaches
/// here — the flag parser refuses those values, because the record's value
/// grammar is one line (§H.2).
pub(crate) fn shell_quote(value: &str) -> String {
    let safe = !value.is_empty()
        && value.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(
                    c,
                    '-' | '_' | '.' | '/' | ':' | '@' | '+' | '=' | ',' | '%' | '~'
                )
        });
    if safe {
        return value.to_string();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// The trailing `-- <pacman args…>` of a run, mirrored verbatim (contract
/// §B.1: forwarded to the `pacman -U` invocation of an install transaction).
fn mirror_pacman_args(inv: &Invocation) -> String {
    match &inv.pacman_args {
        Some(args) if !args.is_empty() => {
            let mut out = String::from(" --");
            for arg in args {
                out.push(' ');
                out.push_str(&shell_quote(arg));
            }
            out
        }
        _ => String::new(),
    }
}

/// Build the one run record for a `--dry-run` plan (contract §H). `rc` is
/// the run's exit code (§H.2): a refusing plan reports its refusal in the
/// record, never a success.
pub fn build_plan_record(
    inv: &Invocation,
    selection: &Selection,
    targets: &[String],
    ranges: &[String],
    budget: &gsa_sched::budget::Budget,
    rc: i32,
) -> RunRecord {
    let selection_source = selection_source(targets, inv.leaf, ranges);

    let plan_action = match inv.family {
        Family::B => PlanAction::Build,
        _ => PlanAction::BuildInstall,
    };
    let plan: Vec<PlanRow> = selection
        .listed
        .iter()
        .map(|(_, id)| PlanRow {
            pkg: id.clone(),
            action: plan_action,
            reason: "ok".to_string(),
        })
        .collect();
    let outcomes: Vec<OutcomeRow> = selection
        .listed
        .iter()
        .map(|(_, id)| OutcomeRow {
            pkg: id.clone(),
            status: RowStatus::NeverStarted,
            rc: None,
            dur: None,
            reason: "dry-run".to_string(),
        })
        .collect();

    // Restated invocation: family + action + the mirrored cluster letters
    // (`f` mirrors; a prune strength never does — and the sync-first `y` of
    // `-Syu` mirrors too, H9), the §H.2 flag values spelled explicitly,
    // then the remaining package ids (a dry run leaves everything remaining).
    let mut command = String::from("gsa ");
    command.push_str(&mirror_verb(inv));
    command.push_str(" --dry-run");
    // `--leaf` is mirrored ONLY in its true form (contract §H.2's flag-rule
    // table): a leaf=no run mirrors nothing — the absence of the flag IS the
    // negation, and `--leaf=no`/`--leaf=yes` are not replayable spellings
    // (§B.8 defines the bare boolean; gap G4's replay hazard).
    if inv.leaf {
        command.push_str(" --leaf");
    }
    command.push_str(&mirror_flags(inv, Some(budget)));
    let listed: Vec<RecipeId> = selection.listed.iter().map(|(_, id)| id.clone()).collect();
    command.push_str(&selection_argv(inv, &listed));
    command.push_str(&mirror_pacman_args(inv));

    RunRecord {
        selection_source,
        order: selection.listed.iter().map(|(_, id)| id.clone()).collect(),
        // A plan dispatches nothing, but it DID resolve a budget: the
        // scalars carry the plan it accepted (F14, §H.2 amendment 1), so a
        // dry run answers "what would this run use" instead of zeros. The
        // resolved values also reach the CONTINUATION as explicit flags, so
        // a plan→run paste keeps the budget it planned with.
        lanes: Some(budget.lanes),
        normal_jobs: Some(budget.normal_jobs),
        core_jobs: Some(budget.core_jobs),
        intensity: budget.intensity.to_string(),
        outcome: "planned".to_string(),
        rc,
        dry_run: true,
        prefetch_warnings: None,
        stamp: gsa_model::RecordStamp {
            started: Some(gsa_model::epoch_now()),
            ended: Some(gsa_model::epoch_now()),
            ..gsa_model::RecordStamp::default()
        },
        plan,
        outcomes,
        continuation: Continuation {
            command,
            remaining: selection.listed.iter().map(|(_, id)| id.clone()).collect(),
            not_mirrored: not_mirrored_of(inv),
            env_required: env_required(inv),
        },
    }
}

/// Build the one run record for a real build run (contract §H): plan rows
/// and `order` from the pre-dispatch pass and the dispatch machine
/// (§H.2 — the supervisor's carried nodes: the selection plus any activated
/// remediation latent), outcome rows as the machine settled them (never
/// re-derived here), and a continuation that restates the resume. The same
/// structure is rendered three ways by the caller (streaming dashboard
/// events during the run, prose summary, machine block).
pub fn build_run_record(
    inv: &Invocation,
    targets: &[String],
    ranges: &[String],
    budget: Option<&gsa_sched::budget::Budget>,
    plan: Vec<PlanRow>,
    order: Vec<RecipeId>,
    outcomes: Vec<OutcomeRow>,
    outcome: &gsa_model::RunOutcome,
    prefetch_warnings: Option<u32>,
) -> RunRecord {
    let selection_source = selection_source(targets, inv.leaf, ranges);

    // Restated invocation (contract §H.2): the mirrored cluster spelling
    // (`f` mirrors, the prune strength `c` never does, and the sync-first
    // `y` of `-Syu` mirrors — H9), the mirrored flags (`--leaf`,
    // `--fail-fast`, `--state-dir`, `--config`, `--no-register-ignorepkg`,
    // the resolved `--lanes`/`--jobs`/`--intensity` values), then the
    // remaining package ids and the `-- <pacman args…>` an install run
    // forwards to its transactions.
    let mut command = String::from(command_prefix(inv));
    command.push_str(&mirror_verb(inv));
    if inv.leaf {
        command.push_str(" --leaf");
    }
    command.push_str(&mirror_flags(inv, budget));

    // `remaining:` — every row not `succeeded`, in row order (§H.2). The
    // `-` placeholder subject of an empty-list plan is NOT a package: naming
    // it made the continuation `gsa -U … -`, which cannot be pasted
    // (blind-review finding, 2026-11-11).
    let remaining: Vec<RecipeId> = outcomes
        .iter()
        .filter(|row| row.status != RowStatus::Succeeded && row.pkg.as_str() != "-")
        .map(|row| row.pkg.clone())
        .collect();
    command.push_str(&selection_argv(inv, &remaining));
    command.push_str(&mirror_pacman_args(inv));
    // A run with nothing left has NO replay: `remaining:` is empty and a
    // selection-less `gsa -S` is a usage error (§B.1), so the line is
    // omitted rather than emitting a command that cannot be pasted
    // (owner decision 2026-11-11). This holds for a standalone run too: its
    // paths are the subjects of its FAILED rows, so a successful one has
    // nothing left to replay.
    if remaining.is_empty() {
        command.clear();
    }

    RunRecord {
        selection_source,
        order,
        lanes: budget.map(|b| b.lanes),
        normal_jobs: budget.map(|b| b.normal_jobs),
        core_jobs: budget.map(|b| b.core_jobs),
        intensity: budget
            .map(|b| b.intensity.to_string())
            .unwrap_or_else(|| "-".to_string()),
        outcome: outcome.outcome.to_string(),
        rc: outcome.rc,
        dry_run: false,
        prefetch_warnings,
        stamp: gsa_model::RecordStamp::default(),
        plan,
        outcomes,
        continuation: Continuation {
            command,
            remaining,
            not_mirrored: not_mirrored_of(inv),
            env_required: env_required(inv),
        },
    }
}

/// The one run record for a `-Sw` fetch-only run (contract §B.4/§H): the
/// plan rows are `fetch` for fetch candidates and `skip <reason>` for
/// non-candidates, the outcome rows are the verdict rows' `format: 2`
/// rendering (`ok` → `succeeded`, `failed` → `failed`, `skipped` →
/// `succeeded` with its skip reason so `remaining:` never re-fetches one),
/// and the continuation restates `gsa -Sw` for whatever did not settle.
/// Fetch verdicts carry their OWN vocabulary on stdout (§D.1); this record
/// is the §H rendering of the same outcomes.
pub fn build_fetch_record(
    inv: &Invocation,
    selection: &Selection,
    targets: &[String],
    ranges: &[String],
    plan: Vec<PlanRow>,
    outcomes: Vec<OutcomeRow>,
    outcome: &gsa_model::RunOutcome,
) -> RunRecord {
    let selection_source = selection_source(targets, inv.leaf, ranges);

    let mut command = format!("{}{}", command_prefix(inv), mirror_verb(inv));
    if inv.dry_run {
        // §H.2: `--dry-run` is mirrored — a fetch run's continuation for a
        // dry run reissues the fetch plan, never a surprise real fetch.
        command.push_str(" --dry-run");
    }
    if inv.leaf {
        command.push_str(" --leaf");
    }
    command.push_str(&mirror_flags(inv, None));
    // `remaining:` — every row not `succeeded`, in row order (§H.2): the
    // fetches to re-run.
    let remaining: Vec<RecipeId> = outcomes
        .iter()
        .filter(|row| row.status != RowStatus::Succeeded)
        .map(|row| row.pkg.clone())
        .collect();
    command.push_str(&selection_argv(inv, &remaining));
    if remaining.is_empty() {
        command.clear();
    }

    RunRecord {
        selection_source,
        order: selection.listed.iter().map(|(_, id)| id.clone()).collect(),
        // A fetch run dispatches no lanes and no build jobs (contract §H.2:
        // the machine block values are the run's, and a fetch-only run has
        // none — 0, not a predicted plan).
        lanes: Some(0),
        normal_jobs: Some(0),
        core_jobs: Some(0),
        intensity: "-".to_string(),
        outcome: outcome.outcome.to_string(),
        rc: outcome.rc,
        dry_run: inv.dry_run,
        // The `prefetch-warnings` scalar belongs to build-run fetch-ahead
        // (owner decision 5); a fetch-only run's verdicts are its rows.
        prefetch_warnings: None,
        stamp: gsa_model::RecordStamp {
            started: Some(run_started()),
            ended: Some(gsa_model::epoch_now()),
            ..gsa_model::RecordStamp::default()
        },
        plan,
        outcomes,
        continuation: Continuation {
            command,
            remaining,
            not_mirrored: not_mirrored_of(inv),
            env_required: env_required(inv),
        },
    }
}

/// The one run record for a `-Sy` version-sync pass (contract §B.4/§H.1,
/// I1-ivy-3). The pass rewrites recipes and builds nothing, so its rows carry
/// the SYNC verdict, never a would-be build action: `skip <reason>` for a
/// deferral (that recipe's rewrite did not happen) and `noop ok` for
/// everything else (a rewrite is an edit to the recipe, not a lane).
///
/// The outcome rows make the deferrals inspectable days later — the whole
/// point of the record: `deferred 99 <key>` per deferral and `succeeded 0 ok`
/// otherwise, so `RunOutcome::compute` earns exactly the pass's own rc
/// (5 deferral-only, 0 clean). The continuation names `-Sy` itself: the
/// pending rewrites are on disk uncommitted, and a deferral is retried by
/// re-running the same pass (`not_mirrored_of` already lists `-Sy`).
pub fn build_sync_record(
    inv: &Invocation,
    members: &[crate::prepare::SyncMember],
    outcomes: Vec<OutcomeRow>,
    outcome: &gsa_model::RunOutcome,
) -> RunRecord {
    let selection_source = selection_source(&inv.targets, inv.leaf, &inv.ranges);
    let order: Vec<RecipeId> = members.iter().map(|member| member.id.clone()).collect();
    let plan: Vec<PlanRow> = members
        .iter()
        .map(|member| PlanRow {
            pkg: member.id.clone(),
            action: match &member.class {
                SyncClass::Defer(_) => PlanAction::Skip,
                SyncClass::Refuse(_) => PlanAction::Refused,
                _ => PlanAction::Noop,
            },
            reason: member.reason.clone(),
        })
        .collect();
    // `remaining:` is every row not `succeeded` (§H.2): the recipes a re-run
    // must revisit, which is exactly the deferral set.
    let remaining: Vec<RecipeId> = outcomes
        .iter()
        .filter(|row| row.status != RowStatus::Succeeded)
        .map(|row| row.pkg.clone())
        .collect();
    let mut command = format!("{}{}", command_prefix(inv), mirror_verb(inv));
    command.push_str(&mirror_flags(inv, None));
    command.push_str(&selection_argv(inv, &remaining));
    if remaining.is_empty() {
        command.clear();
    }
    RunRecord {
        selection_source,
        order,
        // The pass dispatches no lane and no build job (§H.2: `0`, never a
        // predicted plan).
        lanes: Some(0),
        normal_jobs: Some(0),
        core_jobs: Some(0),
        intensity: "-".to_string(),
        outcome: outcome.outcome.to_string(),
        rc: outcome.rc,
        dry_run: inv.dry_run,
        prefetch_warnings: None,
        stamp: gsa_model::RecordStamp {
            started: Some(run_started()),
            ended: Some(gsa_model::epoch_now()),
            ..gsa_model::RecordStamp::default()
        },
        plan,
        outcomes,
        continuation: Continuation {
            command,
            remaining,
            not_mirrored: not_mirrored_of(inv),
            env_required: env_required(inv),
        },
    }
}

/// The `-U` record's per-subject collapse (contract §H.2: "Rows are full —
/// one per selected package"): a multi-row candidate — several PGO hits, a
/// stacked PGO+ABI refusal, a split output set — is ONE package in the run
/// record, so `order`, the plan rows and the outcome rows stay one-to-one
/// under the strict `format: 2` grammar (duplicate rows and duplicate
/// `order` entries are rejected). The seam's per-candidate rows are
/// untouched: they are the FIRST rendering (§E.1), this is the second.
///
/// Merge rules (the record never re-decides — it aggregates what the one
/// decision computed): the plan action is the strongest of the group
/// (`refused` > `parked` > `install` > `skip` > `noop`), the outcome status
/// the worst (`failed` > `interrupted` > `deferred` > `parked` >
/// `never-started` > `succeeded` — so `remaining:` keeps any subject that
/// did not fully succeed), `rc`/`dur` come from the winning outcome row,
/// and the reason is every row's reason in row order joined by single
/// spaces with exact repeats dropped (the reason is the remainder of the
/// line, §H.2 — a join stays grammatical and lossless).
fn collapse_txn_rows(
    plan: Vec<PlanRow>,
    outcomes: Vec<OutcomeRow>,
) -> (Vec<PlanRow>, Vec<OutcomeRow>) {
    fn plan_rank(action: PlanAction) -> u8 {
        match action {
            PlanAction::Refused => 5,
            PlanAction::Parked => 4,
            PlanAction::Install | PlanAction::BuildInstall | PlanAction::Build => 3,
            PlanAction::Skip | PlanAction::Fetch => 2,
            PlanAction::Noop => 1,
        }
    }
    fn status_rank(status: RowStatus) -> u8 {
        match status {
            RowStatus::Failed => 6,
            RowStatus::Interrupted => 5,
            RowStatus::Deferred => 4,
            RowStatus::Parked => 3,
            RowStatus::NeverStarted => 2,
            RowStatus::Succeeded => 1,
        }
    }
    fn join_reasons(reasons: impl Iterator<Item = String>) -> String {
        let mut seen: Vec<String> = Vec::new();
        for reason in reasons {
            if reason.is_empty() || seen.contains(&reason) {
                continue;
            }
            seen.push(reason);
        }
        seen.join(" ")
    }

    let mut plan_order: Vec<RecipeId> = Vec::new();
    let mut plan_groups: Vec<Vec<PlanRow>> = Vec::new();
    for row in plan {
        match plan_order.iter().position(|pkg| *pkg == row.pkg) {
            Some(idx) => plan_groups[idx].push(row),
            None => {
                plan_order.push(row.pkg.clone());
                plan_groups.push(vec![row]);
            }
        }
    }
    let plan: Vec<PlanRow> = plan_groups
        .into_iter()
        .map(|group| {
            let best = group
                .iter()
                .max_by_key(|row| plan_rank(row.action))
                .expect("non-empty group");
            PlanRow {
                pkg: best.pkg.clone(),
                action: best.action,
                reason: join_reasons(group.into_iter().map(|row| row.reason)),
            }
        })
        .collect();

    let mut out_order: Vec<RecipeId> = Vec::new();
    let mut out_groups: Vec<Vec<OutcomeRow>> = Vec::new();
    for row in outcomes {
        match out_order.iter().position(|pkg| *pkg == row.pkg) {
            Some(idx) => out_groups[idx].push(row),
            None => {
                out_order.push(row.pkg.clone());
                out_groups.push(vec![row]);
            }
        }
    }
    let outcomes: Vec<OutcomeRow> = out_groups
        .into_iter()
        .map(|group| {
            let worst = group
                .iter()
                .max_by_key(|row| status_rank(row.status))
                .expect("non-empty group");
            OutcomeRow {
                pkg: worst.pkg.clone(),
                status: worst.status,
                rc: worst.rc,
                dur: worst.dur,
                reason: join_reasons(group.into_iter().map(|row| row.reason)),
            }
        })
        .collect();
    (plan, outcomes)
}

/// The one run record for a `-U` install-from-archives run (contract §H):
/// the plan rows ARE the decision rows' run-record rendering (§E.1 — one
/// decision, one seam; the `--install-decide` stdout is the first rendering,
/// this is the second, the prose summary the third), collapsed per subject
/// ([`collapse_txn_rows`]) so the block is strict-`format: 2`-parseable, the
/// outcome rows come from the transaction result, and the continuation
/// restates the remaining subjects. `-Ua` is one-shot and never mirrored:
/// the continuation reissues `-U` with the remaining subjects named
/// explicitly. A transaction run dispatches no lanes: its budget scalars
/// render `0` (§H.2's strict grammar).
pub fn build_txn_record(
    inv: &Invocation,
    targets: &[String],
    plan: Vec<PlanRow>,
    outcomes: Vec<OutcomeRow>,
    outcome: &gsa_model::RunOutcome,
) -> RunRecord {
    let (plan, outcomes) = collapse_txn_rows(plan, outcomes);
    let source_targets: Vec<String> = if targets.is_empty() && inv.modifiers.contains(&'a') {
        vec!["all".to_string()]
    } else {
        targets.to_vec()
    };
    // A `-U` run installs exactly what it names — no consumer expansion.
    let selection_source = selection_source(&source_targets, true, &[]);

    let mut command = String::from(command_prefix(inv));
    command.push_str(&mirror_verb(inv));
    // `--dry-run` mirrors (§H.2) — a dry txn run's continuation reissues
    // the decision plan, never a surprise real transaction.
    if inv.dry_run {
        command.push_str(" --dry-run");
    }
    // `--leaf` mirrors only in its true form (§H.2's flag-rule table, gap
    // G4). A `-U --leaf` resume that dropped it would re-arm the very wave
    // the operator suppressed (2026-11-18).
    if inv.leaf {
        command.push_str(" --leaf");
    }
    command.push_str(&mirror_flags(inv, None));

    // `remaining:` — every row not `succeeded`, in row order (§H.2). The
    // `-` placeholder subject of an empty-list plan is NOT a package: naming
    // it made the continuation `gsa -U … -`, which cannot be pasted
    // (blind-review finding, 2026-11-11).
    let remaining: Vec<RecipeId> = outcomes
        .iter()
        .filter(|row| row.status != RowStatus::Succeeded && row.pkg.as_str() != "-")
        .map(|row| row.pkg.clone())
        .collect();
    command.push_str(&selection_argv(inv, &remaining));
    command.push_str(&mirror_pacman_args(inv));
    if remaining.is_empty() {
        command.clear();
    }

    // The empty-list plan carries the `-` placeholder subject (§E.3); it is
    // NOT a package. Keeping it in `order` made an empty `-Ua` report
    // `packages=1` while its own row said `noop empty-list` (2026-11-11
    // blind-review finding). An empty order still renders `order: -`.
    let order: Vec<RecipeId> = plan
        .iter()
        .filter(|row| row.pkg.as_str() != "-")
        .map(|row| row.pkg.clone())
        .collect();
    RunRecord {
        selection_source,
        order,
        lanes: None,
        normal_jobs: None,
        core_jobs: None,
        intensity: "-".to_string(),
        outcome: outcome.outcome.to_string(),
        rc: outcome.rc,
        dry_run: inv.dry_run,
        prefetch_warnings: None,
        stamp: gsa_model::RecordStamp {
            started: Some(run_started()),
            ended: Some(gsa_model::epoch_now()),
            ..gsa_model::RecordStamp::default()
        },
        plan,
        outcomes,
        continuation: Continuation {
            command,
            remaining,
            not_mirrored: not_mirrored_of(inv),
            env_required: env_required(inv),
        },
    }
}

/// The `selection-source:` scalar (contract §H.2).
fn selection_source(targets: &[String], leaf: bool, ranges: &[String]) -> String {
    format!(
        "sets={} leaf={} range={}",
        if targets.is_empty() {
            "-".to_string()
        } else {
            targets.join(",")
        },
        if leaf { "yes" } else { "no" },
        if ranges.is_empty() {
            "-".to_string()
        } else {
            ranges.join(",")
        }
    )
}

/// The continuation's `env-required:` list (contract §H.2: environment
/// inputs are warned about, never baked in) — the roster variables actually
/// set in the environment, plus `GSA_STATE_DIR` when the run relocated the
/// state root by flag (the resume needs the same root).
///
/// The roster is `help::ENV_INPUTS` — the ONE table `gsa --help` renders
/// (§B.8), so a name that reaches the help can never be missing here and
/// silently under-report a resume's needs.
fn env_required(inv: &Invocation) -> Vec<String> {
    env_required_with(inv, |name| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(|value| value.to_string_lossy().to_string())
    })
}

/// The pure half of [`env_required`]: `lookup` answers "is this variable
/// set?", so the roster filter is unit-testable without touching the
/// process environment.
fn env_required_with(inv: &Invocation, lookup: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let env: Vec<String> = crate::help::ENV_INPUTS
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| {
            // `--build-dir`/the prompt export GSA_BUILD_DIR to the lane
            // children; that is the run's own choice (mirrored as a flag),
            // not an environment input the resume must reproduce.
            if *name == "GSA_BUILD_DIR" && inv.build_dir.is_some() {
                return false;
            }
            // `--state-dir` mirrors the root as a flag, so the variable is
            // not something the resume must reproduce — and exporting a
            // different one would silently change which root the paste uses
            // (the build root's rule, applied to its twin; blind-review
            // finding, 2026-11-11).
            if *name == "GSA_STATE_DIR" && inv.state_dir.is_some() {
                return false;
            }
            // `NO_COLOR` is PRESENTATION (like `--machine`, never mirrored):
            // a resume picks its own rendering, so it is refused nothing by
            // a continuation that does not restate it.
            if *name == "NO_COLOR" {
                return false;
            }
            // `CI` decides whether THIS process may prompt; a resume assesses
            // its own stream (a paste into a terminal may prompt), so the
            // continuation neither restates it nor warns about it.
            if *name == "CI" {
                return false;
            }
            lookup(name).is_some()
        })
        .map(|name| name.to_string())
        .collect();
    env
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::Family;
    use gsa_model::RecipeId;

    fn selection(n: usize) -> Selection {
        Selection {
            listed: (1..=n)
                .map(|i| (i, RecipeId::new(format!("pkg{i}")).unwrap()))
                .collect(),
            closure_size: n,
            expansion_added: n.saturating_sub(1),
            notes: Vec::new(),
            leaf: false,
            prerequisites_added: Vec::new(),
            expansion_skipped: Vec::new(),
        }
    }

    /// The budget a plan resolved; the record reads its scalars and its
    /// profile name from this one value (there is no second derivation).
    fn test_budget(intensity: &'static str) -> gsa_sched::budget::Budget {
        gsa_sched::budget::Budget {
            resources: None,
            threads: 8,
            memory_gib: 16,
            intensity,
            lanes: 4,
            normal_jobs: 4,
            core_jobs: 4,
        }
    }

    /// A continuation is a paste-back command, so a path that needs quoting
    /// gets it — and a path that does not reads exactly as typed.
    #[test]
    fn continuation_quotes_paths_that_need_it() {
        assert_eq!(shell_quote("/work/build"), "/work/build");
        assert_eq!(shell_quote("~/cache/gsa"), "~/cache/gsa");
        assert_eq!(shell_quote("/work/build space"), "'/work/build space'");
        assert_eq!(shell_quote("/w/o'brien"), r"'/w/o'\''brien'");
        assert_eq!(shell_quote("$(rm -rf /)"), "'$(rm -rf /)'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn dry_run_record_carries_plan_and_continuation() {
        let inv = Invocation {
            output_mode: None,
            family: Family::S,
            action: None,
            modifiers: vec!['c'],
            sync_first: false,
            dry_run: true,
            leaf: false,
            color: crate::style::ColorChoice::Auto,
            targets: vec!["@git".to_string()],
            ranges: Vec::new(),
            deferred_flags: Vec::new(),
            fail_fast: false,
            lanes: None,
            jobs: None,
            intensity: None,
            state_dir: None,
            toolchain: None,
            config: None,
            tail: None,
            keep: None,
            show: None,
            pacman_args: None,
            with: Vec::new(),
            no_prefetch: false,
            prefetch_ahead: None,
            skip: false,
            skip_built: false,
            vcs_skip_tolerance: None,
            no_sync: false,
            build_dir: None,
            no_build_dir_prompt: false,
            no_register_ignorepkg: false,
            allow_broken_rustc: false,
            standalone_root: None,
            standalone_tokens: Vec::new(),
        };
        let record = build_plan_record(
            &inv,
            &selection(2),
            &["@git".to_string()],
            &[],
            &test_budget("xhigh"),
            3,
        );
        assert_eq!(record.outcome, "planned");
        assert_eq!(
            record.rc, 3,
            "the record's rc is the run's exit code (§H.2)"
        );
        assert_eq!(record.plan.len(), 2);
        assert_eq!(record.plan[0].action, PlanAction::BuildInstall);
        // A plan renders the budget it accepted (F14, §H.2 amendment 1),
        // not zeros — a dry run answers "what would this run use".
        assert_eq!(record.lanes, Some(4));
        assert_eq!(record.normal_jobs, Some(4));
        assert_eq!(record.core_jobs, Some(4));
        // The prune strength 'c' is never mirrored; --dry-run is; --leaf only
        // in its true form (G4 — absence IS the negation).
        assert_eq!(
            record.continuation.command,
            "gsa -S --dry-run --lanes 4 --jobs 4 --intensity xhigh pkg1 pkg2"
        );
        // H3: the line is argv-scoped — this run's own `c` prune strength is
        // the only spelling the composed command drops.
        assert_eq!(record.continuation.not_mirrored, vec!["-Sc".to_string()]);
        let block = record.render_machine();
        assert!(block.contains("selection-source: sets=@git leaf=no range=-"));
        assert!(block.contains("pkg1 never-started - - dry-run"));
        assert_eq!(block.matches("dry-run: yes").count(), 1);
    }

    #[test]
    fn build_family_plans_build_rows() {
        let inv = Invocation {
            output_mode: None,
            family: Family::B,
            action: None,
            modifiers: Vec::new(),
            sync_first: false,
            dry_run: true,
            leaf: true,
            color: crate::style::ColorChoice::Auto,
            targets: vec!["mesa-git".to_string()],
            ranges: Vec::new(),
            deferred_flags: Vec::new(),
            fail_fast: false,
            lanes: None,
            jobs: None,
            intensity: None,
            state_dir: None,
            toolchain: None,
            config: None,
            tail: None,
            keep: None,
            show: None,
            pacman_args: None,
            with: Vec::new(),
            no_prefetch: false,
            prefetch_ahead: None,
            skip: false,
            skip_built: false,
            vcs_skip_tolerance: None,
            no_sync: false,
            build_dir: None,
            no_build_dir_prompt: false,
            no_register_ignorepkg: false,
            allow_broken_rustc: false,
            standalone_root: None,
            standalone_tokens: Vec::new(),
        };
        let record = build_plan_record(
            &inv,
            &selection(1),
            &["mesa-git".to_string()],
            &["1..1".to_string()],
            &test_budget("high"),
            0,
        );
        assert_eq!(record.plan[0].action, PlanAction::Build);
        assert_eq!(
            record.continuation.command,
            "gsa -B --dry-run --leaf --lanes 4 --jobs 4 --intensity high pkg1"
        );
        assert_eq!(record.selection_source, "sets=mesa-git leaf=yes range=1..1");
    }

    #[test]
    fn run_record_mirrors_the_resolved_budget_and_restates_remaining() {
        let inv = Invocation {
            output_mode: None,
            family: Family::B,
            action: None,
            modifiers: Vec::new(),
            sync_first: false,
            dry_run: false,
            leaf: false,
            color: crate::style::ColorChoice::Auto,
            targets: vec!["@git".to_string()],
            ranges: Vec::new(),
            deferred_flags: Vec::new(),
            fail_fast: true,
            lanes: None,
            jobs: None,
            intensity: None,
            state_dir: Some("/scratch/state".to_string()),
            toolchain: None,
            config: None,
            tail: None,
            keep: None,
            show: None,
            pacman_args: None,
            with: Vec::new(),
            no_prefetch: false,
            prefetch_ahead: None,
            skip: false,
            skip_built: false,
            vcs_skip_tolerance: None,
            no_sync: false,
            build_dir: None,
            no_build_dir_prompt: false,
            no_register_ignorepkg: false,
            allow_broken_rustc: false,
            standalone_root: None,
            standalone_tokens: Vec::new(),
        };
        let outcomes = vec![
            OutcomeRow {
                pkg: RecipeId::new("pkg1").unwrap(),
                status: RowStatus::Failed,
                rc: Some(1),
                dur: Some(3),
                reason: "build-failed".to_string(),
            },
            OutcomeRow {
                pkg: RecipeId::new("pkg2").unwrap(),
                status: RowStatus::Parked,
                rc: None,
                dur: None,
                reason: "waits-on-failed".to_string(),
            },
            OutcomeRow {
                pkg: RecipeId::new("pkg3").unwrap(),
                status: RowStatus::Succeeded,
                rc: Some(0),
                dur: Some(5),
                reason: "ok".to_string(),
            },
        ];
        let run_outcome = gsa_model::RunOutcome::compute(&outcomes, true, false, false);
        assert_eq!((run_outcome.outcome, run_outcome.rc), ("failed", 1));
        let (plan, order) = plan_and_order(&selection(3), PlanAction::Build);
        let record = build_run_record(
            &inv,
            &["@git".to_string()],
            &[],
            None,
            plan,
            order,
            outcomes,
            &run_outcome,
            None,
        );
        assert_eq!(record.rc, 1);
        assert_eq!(record.outcome, "failed");
        // Remaining is every row not succeeded, in row order (§H.2).
        assert_eq!(
            record
                .continuation
                .remaining
                .iter()
                .map(|id| id.as_str())
                .collect::<Vec<_>>(),
            vec!["pkg1", "pkg2"]
        );
        assert_eq!(
            record.continuation.command,
            "sudo gsa -B --fail-fast --state-dir /scratch/state pkg1 pkg2"
        );
        // H3 (argv-scoped): a run whose argv carried no hidden seam lists
        // none — a seam appears in NEITHER the command NOR the line.
        for seam in ["--lane-job", "--stale-lock-check", "--install-decide"] {
            assert!(!record.continuation.not_mirrored.iter().any(|f| f == seam));
            assert!(!record
                .continuation
                .command
                .split_whitespace()
                .any(|t| t == seam));
        }
        assert!(
            record.continuation.not_mirrored.is_empty(),
            "{:?}",
            record.continuation.not_mirrored
        );
        // --state-dir is mirrored as an explicit flag, which is exactly why
        // the variable is NOT advertised (§H.2: the flag restates the root).
        assert!(record
            .continuation
            .command
            .contains("--state-dir /scratch/state"));
        assert!(!record
            .continuation
            .env_required
            .iter()
            .any(|n| n == "GSA_STATE_DIR"));
    }

    /// The plan/order pair a plain run would carry (one build row per
    /// selection id, in selection order).
    fn plan_and_order(selection: &Selection, action: PlanAction) -> (Vec<PlanRow>, Vec<RecipeId>) {
        let mut plan = Vec::new();
        let mut order = Vec::new();
        for (_, id) in &selection.listed {
            plan.push(PlanRow {
                pkg: id.clone(),
                action: match action {
                    PlanAction::Build => PlanAction::Build,
                    _ => PlanAction::BuildInstall,
                },
                reason: "ok".to_string(),
            });
            order.push(id.clone());
        }
        (plan, order)
    }

    fn inv_for(family: Family) -> Invocation {
        Invocation {
            output_mode: None,
            family,
            action: None,
            modifiers: Vec::new(),
            sync_first: false,
            dry_run: false,
            leaf: false,
            color: crate::style::ColorChoice::Auto,
            targets: Vec::new(),
            ranges: Vec::new(),
            deferred_flags: Vec::new(),
            fail_fast: false,
            lanes: None,
            jobs: None,
            intensity: None,
            state_dir: None,
            toolchain: None,
            config: None,
            tail: None,
            keep: None,
            show: None,
            pacman_args: None,
            with: Vec::new(),
            no_prefetch: false,
            prefetch_ahead: None,
            skip: false,
            skip_built: false,
            vcs_skip_tolerance: None,
            no_sync: false,
            build_dir: None,
            no_build_dir_prompt: false,
            no_register_ignorepkg: false,
            allow_broken_rustc: false,
            standalone_root: None,
            standalone_tokens: Vec::new(),
        }
    }

    /// A standalone run staged the operator's own paths under ids that name a
    /// workspace the next run never recreates: a failed row must not turn that
    /// into a continuation naming the staged id (a replay answers `unknown
    /// reference`). The subjects are the PATHS, quoted as given.
    #[test]
    fn a_deferral_only_sync_pass_records_its_deferrals_and_the_remedy() {
        use crate::prepare::{SyncClass, SyncMember};
        let mut inv = inv_for(Family::S);
        inv.action = Some('y');
        let members = vec![
            SyncMember {
                id: RecipeId::new("acl-git").unwrap(),
                class: SyncClass::Defer("source-unfetchable"),
                reason: "source-unfetchable".to_string(),
            },
            SyncMember {
                id: RecipeId::new("ninja-git").unwrap(),
                class: SyncClass::Continue,
                reason: "ok".to_string(),
            },
        ];
        let outcomes: Vec<OutcomeRow> = members
            .iter()
            .map(|member| match &member.class {
                SyncClass::Defer(key) => OutcomeRow {
                    pkg: member.id.clone(),
                    status: RowStatus::Deferred,
                    rc: Some(99),
                    dur: None,
                    reason: key.to_string(),
                },
                _ => OutcomeRow {
                    pkg: member.id.clone(),
                    status: RowStatus::Succeeded,
                    rc: Some(0),
                    dur: None,
                    reason: "ok".to_string(),
                },
            })
            .collect();
        // §G.1: a deferral-only pass is the deferral class, rc 5 — the same
        // code the pass always returned, now earned by rows.
        let outcome = gsa_model::RunOutcome::compute(&outcomes, false, false, false);
        assert_eq!((outcome.outcome, outcome.rc), ("deferral", 5));
        let record = build_sync_record(&inv, &members, outcomes, &outcome);
        assert_eq!(record.lanes, Some(0), "a sync pass dispatches no lane");
        assert_eq!(record.intensity, "-");
        assert_eq!(record.plan[0].action, PlanAction::Skip);
        assert_eq!(record.plan[0].reason, "source-unfetchable");
        assert_eq!(record.plan[1].action, PlanAction::Noop);
        assert_eq!(record.outcomes[0].status, RowStatus::Deferred);
        assert_eq!(record.outcomes[0].rc, Some(99));
        // The continuation reissues the pass for what it could not answer,
        // and `-Sy` never mirrors (it is this record's own spelling).
        assert_eq!(
            record.continuation.remaining,
            vec![RecipeId::new("acl-git").unwrap()]
        );
        assert!(
            record
                .continuation
                .command
                .starts_with("sudo gsa -Sy acl-git"),
            "{:?}",
            record.continuation.command
        );
        // `-Sy` is the composed command itself, so the run carries no
        // spelling the continuation fails to restate (§H.2 argv-scoped).
        assert!(record.continuation.not_mirrored.is_empty());
        // The block parses as a complete `format: 2` record.
        let rendered = record.render_machine();
        assert!(rendered.contains("acl-git skip source-unfetchable"));
        assert!(rendered.contains("acl-git deferred 99 - source-unfetchable"));
        assert!(rendered.contains("ninja-git noop ok"));
        assert!(rendered.contains("rc: 5"));
    }

    /// A clean pass is rc 0 and names nothing to replay: `remaining:` empty
    /// omits the `command:` line entirely (§H.2 — a selection-less
    /// continuation cannot be pasted).
    #[test]
    fn a_clean_sync_pass_has_no_continuation_command() {
        use crate::prepare::{SyncClass, SyncMember};
        let mut inv = inv_for(Family::S);
        inv.action = Some('y');
        let members = vec![SyncMember {
            id: RecipeId::new("ninja-git").unwrap(),
            class: SyncClass::Continue,
            reason: "ok".to_string(),
        }];
        let outcomes = vec![OutcomeRow {
            pkg: RecipeId::new("ninja-git").unwrap(),
            status: RowStatus::Succeeded,
            rc: Some(0),
            dur: None,
            reason: "ok".to_string(),
        }];
        let outcome = gsa_model::RunOutcome::compute(&outcomes, false, false, false);
        let record = build_sync_record(&inv, &members, outcomes, &outcome);
        assert_eq!(record.continuation.remaining, Vec::new());
        assert_eq!(record.continuation.command, "");
    }

    #[test]
    fn a_failed_standalone_run_continuation_names_the_paths_not_the_staged_ids() {
        let mut inv = inv_for(Family::B);
        inv.standalone_tokens = vec!["/w/recipe dir".to_string()];
        let plan = vec![PlanRow {
            pkg: RecipeId::new("gsa-standalone-1-2").unwrap(),
            action: PlanAction::Build,
            reason: "ok".to_string(),
        }];
        let outcomes = vec![OutcomeRow {
            pkg: RecipeId::new("gsa-standalone-1-2").unwrap(),
            status: RowStatus::Failed,
            rc: Some(1),
            dur: Some(3),
            reason: "build-failed".to_string(),
        }];
        let outcome = gsa_model::RunOutcome::compute(&outcomes, false, false, false);
        let record = build_run_record(
            &inv,
            &["/w/recipe dir".to_string()],
            &[],
            None,
            plan,
            vec![RecipeId::new("gsa-standalone-1-2").unwrap()],
            outcomes,
            &outcome,
            None,
        );
        assert!(
            record.continuation.command.contains("'/w/recipe dir'"),
            "the continuation must restate the path: {}",
            record.continuation.command
        );
        assert!(
            !record.continuation.command.contains("gsa-standalone"),
            "the continuation must not name a staged id: {}",
            record.continuation.command
        );
    }

    /// A run that fully succeeded has nothing to replay — including a
    /// standalone one, whose subjects are the paths of its FAILED rows
    /// (§H.2: `command:` is omitted when `remaining:` is empty).
    #[test]
    fn a_successful_standalone_run_omits_its_continuation() {
        let mut inv = inv_for(Family::B);
        inv.standalone_tokens = vec!["/w/recipe".to_string()];
        let staged = RecipeId::new("gsa-standalone-1-2").unwrap();
        let outcomes = vec![OutcomeRow {
            pkg: staged.clone(),
            status: RowStatus::Succeeded,
            rc: Some(0),
            dur: Some(1),
            reason: "ok".to_string(),
        }];
        let outcome = gsa_model::RunOutcome::compute(&outcomes, false, false, false);
        let record = build_run_record(
            &inv,
            &["/w/recipe".to_string()],
            &[],
            None,
            Vec::new(),
            vec![staged],
            outcomes,
            &outcome,
            None,
        );
        assert!(
            record.continuation.command.is_empty(),
            "a settled run has no replay: {}",
            record.continuation.command
        );
    }

    /// A range indexes the listing, so a replay that dropped it re-expanded a
    /// target into the consumer closure the range had excluded.
    #[test]
    fn a_range_restricted_run_continuation_replays_the_range_and_its_targets() {
        let mut inv = inv_for(Family::S);
        inv.targets = vec!["app".to_string(), "gui".to_string()];
        inv.ranges = vec!["2..2".to_string()];
        let outcomes = vec![OutcomeRow {
            pkg: RecipeId::new("gui").unwrap(),
            status: RowStatus::Failed,
            rc: Some(1),
            dur: Some(2),
            reason: "build-failed".to_string(),
        }];
        let outcome = gsa_model::RunOutcome::compute(&outcomes, false, false, false);
        let record = build_run_record(
            &inv,
            &inv.targets.clone(),
            &inv.ranges.clone(),
            None,
            Vec::new(),
            vec![RecipeId::new("gui").unwrap()],
            outcomes,
            &outcome,
            None,
        );
        let command = &record.continuation.command;
        assert!(
            command.ends_with("app gui 2..2"),
            "the replay restates the targets and the range: {command}"
        );
        assert!(
            !command.ends_with(" gui 2..2 app"),
            "the subjects precede the range: {command}"
        );
    }

    /// The record shape: every env input read by the run is warned about, and a
    /// name outside the roster can never leak in.
    #[test]
    fn env_required_filters_the_help_roster() {
        let mut inv = inv_for(Family::S);
        let set = ["GSA_STATE_DIR", "GSA_CPU_THREADS", "GSA_NOT_A_ROSTER_INPUT"];
        let env = env_required_with(&inv, |name| set.contains(&name).then(|| "1".to_string()));
        assert_eq!(
            env,
            vec!["GSA_STATE_DIR".to_string(), "GSA_CPU_THREADS".to_string()]
        );
        // The roster is help's table (§B.8): every input the help prints is
        // listable, so a documented variable can never be dropped silently.
        for (name, _) in crate::help::ENV_INPUTS {
            // Presentation inputs are documented but never `env-required`:
            // a continuation picks its own rendering (the `--machine` rule),
            // and `CI` likewise assesses its own stream before prompting.
            if *name == "NO_COLOR" || *name == "CI" {
                continue;
            }
            assert!(
                env_required_with(&inv, |n| (n == *name).then(|| "1".to_string()))
                    .iter()
                    .any(|listed| listed == name),
                "roster input '{name}' is not filterable"
            );
        }
        // A `--build-dir` flag is the run's own answer (mirrored as a flag), not
        // an ambient input the resume must reproduce.
        inv.build_dir = Some("/scratch/builds".to_string());
        assert!(
            env_required_with(&inv, |n| (n == "GSA_BUILD_DIR").then(|| "1".to_string())).is_empty()
        );
        // `--state-dir` is mirrored as a flag: the variable is never listed,
        // set or not (an exported one could name another root).
        inv.state_dir = Some("/scratch/state".to_string());
        assert!(
            env_required_with(&inv, |n| (n == "GSA_STATE_DIR").then(|| "1".to_string())).is_empty()
        );
        assert!(env_required_with(&inv, |_| None).is_empty());
        // Without the flag the ambient root IS required.
        inv.state_dir = None;
        assert_eq!(
            env_required_with(&inv, |n| (n == "GSA_STATE_DIR").then(|| "1".to_string())),
            vec!["GSA_STATE_DIR".to_string()]
        );
    }

    /// §H.1: a run-history write failure keeps the record's rc (the record
    /// already reached stdout) but must SAY what is lost — the run will not
    /// appear in `gsa -Mh`, and continuation lookup cannot find it.
    #[test]
    fn a_run_history_failure_names_the_lost_history_not_just_the_error() {
        let dir = std::env::temp_dir().join(format!(
            "gsa-cli-history-{}-{}",
            std::process::id(),
            std::thread::current()
                .name()
                .unwrap_or("t")
                .replace(':', "_")
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        // A FILE where the state root must be: `StateRoot::open` cannot
        // create below it.
        let blocked = dir.join("blocked");
        std::fs::write(&blocked, "not a directory").expect("blocking file");
        let inv = inv_for(Family::B);
        let (plan, order) = plan_and_order(&selection(1), PlanAction::Build);
        let outcomes = vec![OutcomeRow {
            pkg: RecipeId::new("pkg1").unwrap(),
            status: RowStatus::Succeeded,
            rc: Some(0),
            dur: Some(1),
            reason: "ok".to_string(),
        }];
        let run_outcome = gsa_model::RunOutcome::compute(&outcomes, false, false, false);
        let record = build_run_record(
            &inv,
            &["pkg1".to_string()],
            &[],
            None,
            plan,
            order,
            outcomes,
            &run_outcome,
            None,
        );
        let mut out: Vec<u8> = Vec::new();
        let mut err: Vec<u8> = Vec::new();
        emit_machine_record(&mut out, &record, &blocked, &mut err);
        let note = String::from_utf8(err).expect("utf-8 note");
        assert!(note.contains("run history not persisted"), "{note}");
        assert!(
            note.contains("'gsa -Mh'") && note.contains("continuation lookup"),
            "the failure must name the consequence, not only the error: {note}"
        );
        assert!(
            String::from_utf8(out)
                .expect("utf-8 record")
                .contains("--- run record end ---"),
            "the record still renders and its rc stands"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decision_rows_map_to_plan_rows() {
        use gsa_model::Decision;
        let cases = [
            (Decision::Install, "install", PlanAction::Install),
            (Decision::Skip, "already-current", PlanAction::Skip),
            (Decision::Refuse, "pgo-hit", PlanAction::Refused),
            (Decision::Noop, "empty-list", PlanAction::Noop),
            (Decision::Parked, "waits-on-deferred", PlanAction::Parked),
        ];
        for (decision, reason, action) in cases {
            let row = DecisionRow {
                subject: "mesa-git".to_string(),
                decision,
                reason: reason.to_string(),
            };
            let plan = decision_plan_row(&row);
            assert_eq!(plan.pkg.as_str(), "mesa-git");
            assert_eq!(plan.action, action, "{decision:?}");
            assert_eq!(plan.reason, reason);
        }
        // A `-` subject maps fine (contract §E.3 `empty-list` rows).
        let row = DecisionRow {
            subject: "-".to_string(),
            decision: Decision::Noop,
            reason: "empty-list".to_string(),
        };
        assert_eq!(decision_plan_row(&row).pkg.as_str(), "-");
    }

    #[test]
    fn subjects_that_are_not_recipe_ids_are_sanitized_not_dropped() {
        assert_eq!(subject_id("mesa-git").as_str(), "mesa-git");
        let id = subject_id("weird subject/with:symbols");
        assert!(RecipeId::new(id.as_str()).is_ok());
        assert!(!id.as_str().contains('/'));
        assert_eq!(subject_id("").as_str(), "unnamed");
    }

    #[test]
    fn install_run_flags_mirror_and_hidden_seams_never_do() {
        let mut inv = inv_for(Family::S);
        inv.fail_fast = true;
        inv.config = Some("/etc/pacman.conf".to_string());
        inv.no_register_ignorepkg = true;
        inv.deferred_flags = vec![
            "--no-register-ignorepkg".to_string(),
            "--register-ignorepkg".to_string(),
        ];
        inv.pacman_args = Some(vec!["--overwrite".to_string(), "*".to_string()]);
        // One failed row keeps a subject for the continuation: a fully
        // successful run has nothing to replay (§H.2).
        let outcomes = vec![OutcomeRow {
            pkg: RecipeId::new("pkg1").unwrap(),
            status: RowStatus::Failed,
            rc: Some(1),
            dur: Some(1),
            reason: "build-failed".to_string(),
        }];
        let run_outcome = gsa_model::RunOutcome::compute(&outcomes, true, false, false);
        let (plan, order) = plan_and_order(&selection(1), PlanAction::BuildInstall);
        let record = build_run_record(
            &inv,
            &["pkg1".to_string()],
            &[],
            None,
            plan,
            order,
            outcomes,
            &run_outcome,
            None,
        );
        let command = record.continuation.command.clone();
        // A privileged run replays as root from the operator's shell.
        assert!(command.starts_with("sudo gsa -S"), "{command}");
        assert!(command.contains("--fail-fast"), "{command}");
        assert!(command.contains("--config /etc/pacman.conf"), "{command}");
        assert!(command.contains("--no-register-ignorepkg"), "{command}");
        // Pacman args are shell-quoted too: a bare `*` would glob on paste.
        assert!(command.contains(" -- --overwrite '*'"), "{command}");
        // The hidden seam this run actually carried is listed (H3 is
        // argv-scoped), and its exact token never lands in the command —
        // the mirrored `--no-register-ignorepkg` is a different token.
        assert_eq!(
            record.continuation.not_mirrored,
            vec!["--register-ignorepkg".to_string()]
        );
        assert!(!command
            .split_whitespace()
            .any(|t| t == "--register-ignorepkg"));
    }

    #[test]
    fn txn_record_collapses_multi_row_candidates_and_keeps_budgets_integer() {
        use gsa_model::Decision;
        // One candidate refusing on two PGO hits plus a stacked ABI row —
        // three decision rows, ONE package in the record (§H.2).
        let rows = [
            ("mesa-git", Decision::Refuse, "pgo-hit /train/a.gcda"),
            ("mesa-git", Decision::Refuse, "pgo-hit /train/b.gcda"),
            (
                "mesa-git",
                Decision::Refuse,
                "abi-soname /a libfoo.so=1-64 1 2",
            ),
        ];
        let plan: Vec<PlanRow> = rows
            .iter()
            .map(|(subject, decision, reason)| {
                decision_plan_row(&DecisionRow {
                    subject: subject.to_string(),
                    decision: *decision,
                    reason: reason.to_string(),
                })
            })
            .collect();
        let outcomes = vec![
            OutcomeRow {
                pkg: RecipeId::new("mesa-git").unwrap(),
                status: RowStatus::NeverStarted,
                rc: None,
                dur: None,
                reason: "install-refused pgo-hit /train/a.gcda".to_string(),
            },
            OutcomeRow {
                pkg: RecipeId::new("mesa-git").unwrap(),
                status: RowStatus::Succeeded,
                rc: Some(0),
                dur: Some(1),
                reason: "ok".to_string(),
            },
        ];
        let mut inv = inv_for(Family::U);
        inv.modifiers = vec!['a'];
        let run_outcome = gsa_model::RunOutcome::compute(&outcomes, false, false, true);
        let record = build_txn_record(&inv, &[], plan, outcomes, &run_outcome);

        assert_eq!(record.order.len(), 1, "order must not repeat a subject");
        assert_eq!(record.plan.len(), 1);
        assert_eq!(record.plan[0].action, PlanAction::Refused);
        assert_eq!(
            record.plan[0].reason,
            "pgo-hit /train/a.gcda pgo-hit /train/b.gcda abi-soname /a libfoo.so=1-64 1 2"
        );
        assert_eq!(record.outcomes.len(), 1);
        // The worst row wins, so a partly-succeeded subject stays in
        // `remaining:` — and one subject appears there once.
        assert_eq!(record.outcomes[0].status, RowStatus::NeverStarted);
        assert_eq!(record.continuation.remaining.len(), 1);

        // Strict §H.2 grammar: budget scalars are integers, rows agree with
        // the order scalar one position each.
        let block = record.render_machine();
        for line in ["lanes: 0", "normal-jobs: 0", "core-jobs: 0"] {
            assert!(block.contains(line), "{line} missing:\n{block}");
        }
        assert!(!block.contains("lanes: -"), "{block}");
    }

    #[test]
    fn a_transaction_record_starts_when_the_run_started() {
        // The record answers "when did this run begin", not "when did it
        // finish": a transaction stamps the dispatch instant captured once,
        // so a long `-U` does not claim it took zero seconds.
        set_run_started_for_test(1_700_000_000);
        let inv = inv_for(Family::U);
        let outcome = gsa_model::RunOutcome::compute(&[], false, false, false);
        let record = build_txn_record(&inv, &[], Vec::new(), Vec::new(), &outcome);
        assert_eq!(record.stamp.started, Some(1_700_000_000));
        assert!(
            record.stamp.ended.unwrap_or(0) > 1_700_000_000,
            "ended is the record's own clock: {:?}",
            record.stamp.ended
        );
    }

    #[test]
    fn plan_record_mirrors_leaf_only_in_its_true_form() {
        // G4: `--leaf=no`/`--leaf=yes` are not replayable spellings — a
        // continuation mirrors `--leaf` or nothing (absence IS the negation).
        let mut inv = inv_for(Family::S);
        inv.leaf = true;
        let record = build_plan_record(
            &inv,
            &selection(1),
            &["pkg1".to_string()],
            &[],
            &test_budget("xhigh"),
            0,
        );
        assert!(
            record
                .continuation
                .command
                .split(' ')
                .any(|tok| tok == "--leaf"),
            "{}",
            record.continuation.command
        );

        inv.leaf = false;
        let record = build_plan_record(
            &inv,
            &selection(1),
            &["pkg1".to_string()],
            &[],
            &test_budget("xhigh"),
            0,
        );
        assert!(
            !record.continuation.command.contains("--leaf"),
            "{}",
            record.continuation.command
        );
    }

    #[test]
    fn txn_record_renders_decision_rows_and_one_shot_u_a_is_not_mirrored() {
        use gsa_model::Decision;
        let mut inv = inv_for(Family::U);
        inv.modifiers = vec!['a', 'f'];
        inv.targets = Vec::new();
        let plan = vec![decision_plan_row(&DecisionRow {
            subject: "mesa-git".to_string(),
            decision: Decision::Install,
            reason: "ok".to_string(),
        })];
        // A failed row keeps a subject for the continuation (§H.2: a
        // successful run has nothing to replay and omits `command:`).
        let outcomes = vec![OutcomeRow {
            pkg: RecipeId::new("mesa-git").unwrap(),
            status: RowStatus::Failed,
            rc: Some(1),
            dur: Some(2),
            reason: "install-failed boom".to_string(),
        }];
        let run_outcome = gsa_model::RunOutcome::compute(&outcomes, true, false, false);
        let record = build_txn_record(&inv, &[], plan, outcomes, &run_outcome);
        assert_eq!(record.plan[0].action, PlanAction::Install);
        assert_eq!(record.selection_source, "sets=all leaf=yes range=-");
        assert_eq!(record.rc, 1);
        // `-Ua` is one-shot (never mirrored); `f` mirrors.
        assert_eq!(record.continuation.not_mirrored, vec!["-Ua".to_string()]);
        assert!(
            record.continuation.command.starts_with("sudo gsa -Uf"),
            "{}",
            record.continuation.command
        );
        assert!(!record.continuation.command.contains("-Ua"));
    }

    #[test]
    fn maint_spellings_and_sub_flags_are_never_mirrored() {
        // §L.1's three places: every `-M` spelling and every §B.7 sub-flag
        // lands in the continuation flag-rule table as not-mirrored — a
        // maintain action is one-shot and a continuation must never replay
        // one.
        for spelling in [
            "-Ma",
            "-Mc",
            "-Mcc",
            "-Mccc",
            "-Md",
            "-Mi",
            "-Ml",
            "-Mm",
            "-Ms",
            "-Mw",
            "-Mh",
            "--fix",
            "--refresh-ownership",
            "--prune",
            "--backfill",
            "--tail",
            "--keep",
            "--show",
            "--add",
            "--remove",
            "--noconfirm",
            crate::args::EXPORT_BUILD_HISTORY_FLAG,
            "--build-history-user",
        ] {
            assert!(
                NOT_MIRRORED.contains(&spelling),
                "{spelling} must be in the not-mirrored list"
            );
        }
        // A build continuation's `command:` carries no -M token at all.
        let mut inv = inv_for(Family::B);
        inv.targets = vec!["pkg1".to_string()];
        let record = build_plan_record(
            &inv,
            &selection(1),
            &["pkg1".to_string()],
            &[],
            &test_budget("xhigh"),
            0,
        );
        let command = record.continuation.command.clone();
        assert!(
            !command.split_whitespace().any(|tok| tok.starts_with("-M")),
            "{command}"
        );
    }

    #[test]
    fn not_mirrored_is_argv_scoped_never_a_roster() {
        // H3 (2026-10-28): the line lists ONLY the run's own argv spellings
        // the composed command does not restate — a run that mirrors
        // everything it carried lists nothing at all.
        let mut inv = inv_for(Family::B);
        assert!(not_mirrored_of(&inv).is_empty());
        // The un-mirrored cluster spelling: `c` never mirrors, `f` does.
        inv.modifiers = vec!['c', 'f'];
        assert_eq!(not_mirrored_of(&inv), vec!["-Bc".to_string()]);
        // A one-shot action spelling the command drops whole (`-Ua`).
        let mut txn = inv_for(Family::U);
        txn.modifiers = vec!['a'];
        assert_eq!(not_mirrored_of(&txn), vec!["-Ua".to_string()]);
        // Parse-deferred globals the run carried (mirrored flags never list).
        let mut deferred = inv_for(Family::B);
        deferred.deferred_flags = vec!["--quiet".to_string(), "--skip".to_string()];
        assert_eq!(not_mirrored_of(&deferred), vec!["--quiet".to_string()]);
        // The output-mode override (a resume picks its own).
        let mut machine = inv_for(Family::B);
        machine.output_mode = Some(crate::output::Mode::Machine);
        assert_eq!(not_mirrored_of(&machine), vec!["--machine".to_string()]);
        // Order: the run's own spelling first, then flag-rule-table order.
        let mut mixed = inv_for(Family::B);
        mixed.modifiers = vec!['c'];
        mixed.deferred_flags = vec!["--verbose".to_string(), "--quiet".to_string()];
        assert_eq!(
            not_mirrored_of(&mixed),
            vec![
                "-Bc".to_string(),
                "--quiet".to_string(),
                "--verbose".to_string()
            ]
        );
    }

    #[test]
    fn sync_first_mirrors_the_y_so_the_record_restates_the_sync() {
        // H9 honesty: a `-Syu` run's continuation is `gsa -Syu …`, never a
        // silent downgrade to `-Su` (which updates with NO sync pass).
        let mut inv = inv_for(Family::S);
        inv.action = Some('u');
        inv.sync_first = true;
        inv.targets = vec!["pkg1".to_string()];
        let (plan, order) = plan_and_order(&selection(1), PlanAction::Build);
        let outcomes = vec![OutcomeRow {
            pkg: RecipeId::new("pkg1").unwrap(),
            status: RowStatus::Succeeded,
            rc: Some(0),
            dur: Some(1),
            reason: "ok".to_string(),
        }];
        let run_outcome = gsa_model::RunOutcome::compute(&outcomes, false, false, false);
        let record = build_run_record(
            &inv,
            &["pkg1".to_string()],
            &[],
            None,
            plan,
            order,
            outcomes,
            &run_outcome,
            None,
        );
        // A successful run has nothing to replay: the command is omitted
        // rather than emitted selection-less (§H.2, owner decision
        // 2026-11-11). The full spelling still withholds nothing.
        assert_eq!(record.continuation.command, "");
        assert!(record.continuation.not_mirrored.is_empty());
    }

    #[test]
    fn mirrored_value_flags_are_shell_quoted() {
        let mut inv = inv_for(Family::B);
        inv.toolchain = Some("my clang".to_string());
        inv.vcs_skip_tolerance = Some(2);
        inv.prefetch_ahead = Some("3 x".to_string());
        let mirrored = mirror_flags(&inv, None);
        assert!(mirrored.contains("--toolchain 'my clang'"), "{mirrored}");
        assert!(mirrored.contains("--vcs-skip-tolerance 2"), "{mirrored}");
        assert!(mirrored.contains("--prefetch-ahead '3 x'"), "{mirrored}");
    }
}
