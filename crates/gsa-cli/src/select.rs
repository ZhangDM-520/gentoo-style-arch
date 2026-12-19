//! Selection semantics (contract §C): reference resolution, groups/sets,
//! consumer expansion, and index ranges.
//!
//! Exact lookup only — a typo is NEVER auto-corrected. A case-variant id and
//! a pacman package name (split outputs included) DO resolve, and the
//! substitution is announced; anything else is a usage error naming the
//! unknown reference and its nearest candidates.

use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, Write};

use gsa_graph::Graph;
use gsa_model::{Group, RecipeId, Tag};
use gsa_recipe::freshness::{vcs_source_ref_info, RefKind, VcsRef};
use gsa_recipe::{RecipeDb, SourceKind};
use gsa_topo::ProjectConfig;

use crate::prompt::{self, AppRow, PromptOutcome};
use crate::world::InstalledWorld;

/// Everything selection needs: the loaded config, the validated graph, the
/// recipe cache, and the kv user sets (I5 — `@name` resolves over the kv
/// `-Ms` write side ∪ the committed `config/sets/`).
pub struct Ctx<'a> {
    pub project: &'a ProjectConfig,
    pub graph: &'a Graph<'a>,
    pub db: &'a RecipeDb,
    pub user_sets: Vec<(String, Vec<String>)>,
}

/// The kv user sets of the run's state root (the `-Ms` write side): one
/// `(name, members)` per `set:<name>` key. I5's second half of `@name`
/// resolution — a set named only in kv was invisible to selections before.
/// Missing state returns empty; unreadable or corrupt kv refuses cleanly.
pub fn load_user_sets(
    inv: &crate::args::Invocation,
) -> Result<Vec<(String, Vec<String>)>, UserSetsError> {
    load_user_sets_at(inv.state_dir.as_deref())
}

/// Why a user-sets read failed. The two classes exit differently: an unusable
/// state-root SETTING is the argv's problem (§G.1 rc 2), while a kv store that
/// exists and cannot be read is a startup refusal (rc 3).
#[derive(Debug)]
pub enum UserSetsError {
    /// The state-root setting itself is unusable (`--state-dir`/`GSA_STATE_DIR`
    /// with whitespace, an unabsolutizable path, …).
    Usage(String),
    /// The kv store is BROKEN, not absent (contract §C.2, AGENTS.md rule 71):
    /// degrading to the committed half would silently shrink `@set` and skip
    /// members, so the run refuses instead.
    Broken(String),
}

impl std::fmt::Display for UserSetsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UserSetsError::Usage(message) | UserSetsError::Broken(message) => f.write_str(message),
        }
    }
}

/// The `Exit` a user-sets read failure owes (contract §C.2).
pub fn user_sets_exit(error: UserSetsError) -> crate::exit::Exit {
    match error {
        UserSetsError::Usage(message) => crate::exit::Exit::usage(message),
        UserSetsError::Broken(message) => crate::exit::Exit::refuse_note(format!("gsa: {message}")),
    }
}

/// `load_user_sets` for a caller with no parsed invocation (completion):
/// `state_dir` is the `--state-dir` value, `None` for the resolution ladder.
pub fn load_user_sets_at(
    state_dir: Option<&str>,
) -> Result<Vec<(String, Vec<String>)>, UserSetsError> {
    let state = gsa_model::config::resolve_state_dir(state_dir).map_err(UserSetsError::Usage)?;
    // A state root that EXISTS as a non-directory holds no stores at all, and
    // the state-root gate is what refuses that invocation with a record
    // (run-record §3's startup refusal). Treating it as an unreadable store
    // here would answer rc 3 first, without the record — so this one case
    // answers "no user sets" and lets the gate speak.
    if std::fs::symlink_metadata(&state)
        .map(|meta| !meta.is_dir())
        .unwrap_or(false)
    {
        return Ok(Vec::new());
    }
    // Read-only handle: loading user sets is a pure read (§D.1 "touches
    // nothing else") — a dry or refused run must never create `index/`,
    // `runs/`, `kv/` just to learn a set is empty.
    let root = gsa_state::StateRoot::open_readonly(&state);
    let (pairs, corrupt) =
        gsa_state::Kv::list(&root).map_err(|e| UserSetsError::Broken(e.to_string()))?;
    if let Some(refusal) = gsa_state::CorruptLine::refusal(&corrupt, "the key-value store") {
        return Err(UserSetsError::Broken(refusal));
    }
    Ok(pairs
        .into_iter()
        .filter_map(|(key, value)| {
            let name = key.strip_prefix("set:")?.to_string();
            let members = value
                .split_whitespace()
                .map(|token| token.to_string())
                .collect();
            Some((name, members))
        })
        .collect())
}

/// A selection refusal (usage class, contract §G.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectError {
    pub message: String,
    /// The operator declined a prompt (`q`/EOF) instead of making a bad
    /// request: a refusal class (§G.1 rc 3), never a usage error.
    pub declined: bool,
    pub unknown: bool,
}

impl SelectError {
    pub fn new(message: impl Into<String>) -> Self {
        SelectError {
            message: message.into(),
            declined: false,
            unknown: false,
        }
    }

    /// The operator said no at an interactive prompt.
    pub fn declined(message: impl Into<String>) -> Self {
        SelectError {
            message: message.into(),
            declined: true,
            unknown: false,
        }
    }

    /// The typed exit this error is (§G.1): a declined prompt is rc 3, every
    /// other selection failure is the usage class.
    pub fn into_exit(self) -> crate::exit::Exit {
        if self.declined {
            crate::exit::Exit::Refuse(crate::exit::Refusal::noted(
                crate::exit::RefusalClass::PromptDeclined,
                vec![format!("gsa: {}", self.message)],
            ))
        } else {
            crate::exit::Exit::Usage(self.message)
        }
    }
}

impl std::fmt::Display for SelectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SelectError {}

/// A resolved selection: the ordered listing a range addresses.
#[derive(Clone, Debug)]
pub struct Selection {
    /// `(anchor, recipe)` in canonical build order; anchors are 1-based
    /// positions in the unfiltered closure and survive filtering with gaps.
    pub listed: Vec<(usize, RecipeId)>,
    /// Size of the unfiltered closure — the anchor space a range addresses
    /// and wave additions anchor after.
    pub closure_size: usize,
    /// How many listed members came from consumer expansion beyond the seeds
    /// (0 for `--leaf`). Measured over the ROWS THE SELECTION CARRIES — the
    /// post-prompt, post-range listed set — never the pre-range closure: a
    /// range slices an already-expanded listing (§C.3), so counting the
    /// closure would report an expansion the plan does not contain.
    pub expansion_added: usize,
    /// Announced substitutions (case-variant ids, package names), for stderr.
    pub notes: Vec<String>,
    /// The operator asked for EXACT selection (`--leaf`, §B.8/§C.3). The
    /// wave gate reads it here rather than from the argv so the one
    /// `Selection` a verb carries cannot disagree with the `--leaf` that
    /// produced it (a wave is diagnostic under it, §E.3 amendment 2026-11-18).
    pub leaf: bool,
    /// The §C.3 missing build-order prerequisites a RUN of this selection
    /// adds (empty for `--leaf`, for an installed prerequisite, and for a
    /// listing that could not ask). `-Sl` prints it, because the listing is
    /// the only surface an operator has before a run and it must not hide a
    /// selection that grows (R2-juno-5).
    pub prerequisites_added: Vec<RecipeId>,
    /// Consumers the expansion left out because the installed world does not
    /// contain them (empty under `--leaf`, for a verb with no installed view,
    /// and when nothing was skipped). Runs stay silent about it — the `-Sl`
    /// listing names them, its one inspection surface (§C.3 amendment
    /// 2026-11-20).
    pub expansion_skipped: Vec<RecipeId>,
}

/// One parsed index range (`N..M`, `N..`, `..M`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RangeSpec {
    pub start: Option<u32>,
    pub end: Option<u32>,
}

/// Parse a range token. `..` splits it; each side is digits or empty, and at
/// least one side must carry an index.
pub fn parse_range(token: &str) -> Result<RangeSpec, SelectError> {
    let parts: Vec<&str> = token.split("..").collect();
    if parts.len() != 2 {
        return Err(SelectError::new(format!(
            "invalid range '{token}' — expected N..M, N.., or ..M (e.g. 22..38)"
        )));
    }
    let side = |s: &str| -> Result<Option<u32>, SelectError> {
        if s.is_empty() {
            return Ok(None);
        }
        if !s.chars().all(|c| c.is_ascii_digit()) {
            return Err(SelectError::new(format!(
                "invalid range '{token}' — expected N..M, N.., or ..M (e.g. 22..38)"
            )));
        }
        s.parse::<u32>()
            .map(Some)
            .map_err(|_| SelectError::new(format!("invalid range '{token}' — index out of range")))
    };
    let start = side(parts[0])?;
    let end = side(parts[1])?;
    if start.is_none() && end.is_none() {
        return Err(SelectError::new(format!(
            "invalid range '{token}' — expected N..M, N.., or ..M (e.g. 22..38)"
        )));
    }
    Ok(RangeSpec { start, end })
}

/// Damerau-free Levenshtein distance, used only to rank typo candidates.
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = if ca == cb { 0 } else { 1 };
            cur[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Nearest candidates for a reference that did not resolve: the closest
/// recipe ids, package names and `@` namespace names. Ranked, bounded, and
/// deterministic.
pub fn nearest_candidates(ctx: &Ctx<'_>, query: &str, namespace: bool) -> Vec<String> {
    let mut pool: Vec<String> = Vec::new();
    if namespace {
        for group in gsa_model::Group::ROSTER {
            pool.push(format!("@{}", group.as_str()));
        }
        for set in &ctx.project.sets {
            pool.push(format!("@{}", set.name));
        }
        for (name, _) in &ctx.user_sets {
            pool.push(format!("@{name}"));
        }
    } else {
        for record in ctx.graph.records() {
            pool.push(record.id.as_str().to_string());
        }
        for (pkgname, _) in ctx.db.pkgnames_sorted() {
            pool.push(pkgname);
        }
    }
    let lower = query.to_ascii_lowercase();
    let mut scored: Vec<(usize, String)> = pool
        .into_iter()
        .map(|candidate| {
            let distance = edit_distance(&lower, &candidate.to_ascii_lowercase());
            (distance, candidate)
        })
        .filter(|(distance, candidate)| {
            let len = query.chars().count();
            *distance <= (len / 2).max(2)
                || candidate.to_ascii_lowercase().contains(&lower)
                || lower.contains(&candidate.to_ascii_lowercase())
        })
        .collect();
    scored.sort();
    scored.dedup_by(|a, b| a.1 == b.1);
    scored.into_iter().map(|(_, c)| c).take(5).collect()
}

fn unknown_reference(ctx: &Ctx<'_>, token: &str, namespace: bool) -> SelectError {
    // A bare integer is an INDEX, not a name: it addresses a position in a
    // listing (`gsa -Sl`, `-S <range>`), so the useful answer is the range
    // grammar — never a "nearest candidate" hunt that offers a package
    // alphabetically close to a number (blind review, 2026-11-11).
    if token.chars().all(|c| c.is_ascii_digit()) && !token.is_empty() {
        return SelectError::new(format!(
            "'{token}' is an index, not a reference — indices address a selection: print one with 'gsa -Sl <target>' and pass the position as a range ('{token}..{token}'), or see the range grammar in 'gsa --help'"
        ));
    }
    let candidates = nearest_candidates(ctx, token, namespace);
    let mut error = if candidates.is_empty() {
        SelectError::new(format!("unknown reference '{token}'"))
    } else {
        SelectError::new(format!(
            "unknown reference '{token}' (nearest candidates: {})",
            candidates.join(", ")
        ))
    };
    error.unknown = !namespace;
    error
}

const MAX_SET_DEPTH: usize = 4;

/// The frontend snapshot suffix: `<id>-snapshot` is an INPUT spelling for a
/// recipe whose primary VCS source is an immutable `#commit=` pin. The recipe
/// keeps its `-git` name everywhere — the run record, listing and plan always
/// print the true id, because a record must not misname the package it
/// installed. A real id that ends in `-snapshot` (`gcc-snapshot`) is resolved
/// by the exact-id branch first, so the alias can never shadow it.
const SNAPSHOT_SUFFIX: &str = "-snapshot";

/// The ref the recipe's primary (first) VCS source tracks. `None` for a
/// recipe with no VCS source at all (a release tarball is not a snapshot).
fn primary_vcs_ref(ctx: &Ctx<'_>, id: &str) -> Option<VcsRef> {
    let meta = ctx.db.get(id)?;
    let primary = meta
        .sources()
        .into_iter()
        .find(|source| matches!(source.kind, SourceKind::Vcs(_)))?;
    vcs_source_ref_info(&primary.location)
}

/// How a refusal names the ref a non-snapshot recipe tracks.
fn tracked_ref_label(reference: &VcsRef) -> String {
    match &reference.kind {
        RefKind::Default => "the VCS default ref".to_string(),
        RefKind::Revision => format!("#{}", reference.value),
        RefKind::Commit => format!("#commit={}", reference.value),
        RefKind::Branch => format!("#branch={}", reference.value),
        RefKind::Tag => format!("#tag={}", reference.value),
        RefKind::Other(kind) => format!("#{kind}={}", reference.value),
    }
}

/// Resolve a `<id>-snapshot` alias: the true id when `base`'s primary VCS
/// source is a `#commit=` pin, a usage refusal naming the ref it tracks
/// otherwise. `NotAnAlias` means no alias branch applies and the ordinary
/// unknown-reference path owns the token.
enum SnapshotAlias {
    Resolved(usize, String),
    Refused(String),
    NotAnAlias,
}

fn resolve_snapshot_alias(ctx: &Ctx<'_>, token: &str) -> SnapshotAlias {
    let Some(base) = token.strip_suffix(SNAPSHOT_SUFFIX) else {
        return SnapshotAlias::NotAnAlias;
    };
    if base.is_empty() {
        return SnapshotAlias::NotAnAlias;
    }
    let Some(index) = ctx.graph.index_of(base) else {
        return SnapshotAlias::NotAnAlias;
    };
    match primary_vcs_ref(ctx, base) {
        Some(reference) if reference.kind == RefKind::Commit => SnapshotAlias::Resolved(
            index,
            format!(
                "snapshot alias: '{token}' -> '{base}' (pinned at {})",
                reference.value
            ),
        ),
        Some(reference) => SnapshotAlias::Refused(format!(
            "'{base}' is not a snapshot: it tracks {} — only a recipe whose primary VCS source carries '#commit=<sha>' resolves as '{token}'",
            tracked_ref_label(&reference)
        )),
        None => SnapshotAlias::Refused(format!(
            "'{base}' is not a snapshot: it has no VCS source — only a recipe whose primary VCS source carries '#commit=<sha>' resolves as '{token}'"
        )),
    }
}

/// Resolve one reference to seed record indices. Notes describe announced
/// substitutions (case-variant id, package name → recipe) and belong on
/// stderr so stdout stays machine-readable.
pub fn resolve_ref(
    ctx: &Ctx<'_>,
    token: &str,
    depth: usize,
) -> Result<(Vec<usize>, Vec<String>), SelectError> {
    let mut notes = Vec::new();
    if let Some(name) = token.strip_prefix('@') {
        if let Some(group) = gsa_model::Group::from_name(name) {
            let members = ctx
                .graph
                .records()
                .iter()
                .enumerate()
                .filter(|(_, r)| {
                    r.groups.contains(&group) && !crate::external::is_external_record(r)
                })
                .map(|(i, _)| i)
                .collect();
            return Ok((members, notes));
        }
        // I5: `@name` resolves over the kv user-sets ∪ the committed
        // `config/sets/` — a name in either half resolves, and the members
        // are the union (the two sides drift and the drift is REPORTED by
        // `-Ms`; a selection sees both halves).
        let config_set = ctx.project.set(name);
        let kv_set = ctx.user_sets.iter().find(|(set_name, _)| set_name == name);
        if config_set.is_some() || kv_set.is_some() {
            if depth >= MAX_SET_DEPTH {
                return Err(SelectError::new(format!(
                    "set '@{name}' nests too deeply (possible recursion between sets)"
                )));
            }
            let mut indices = Vec::new();
            let mut seen: Vec<String> = Vec::new();
            let config_members = config_set
                .map(|set| set.members.clone())
                .unwrap_or_default();
            let kv_members = kv_set
                .map(|(_, members)| members.clone())
                .unwrap_or_default();
            for member in config_members.iter().chain(kv_members.iter()) {
                if seen.iter().any(|m| m == member) {
                    continue;
                }
                seen.push(member.clone());
                let (found, member_notes) = resolve_ref(ctx, member, depth + 1)
                    .map_err(|e| SelectError::new(format!("set '@{name}': {e}")))?;
                indices.extend(found);
                notes.extend(member_notes);
            }
            return Ok((indices, notes));
        }
        return Err(unknown_reference(ctx, token, true));
    }

    if token.contains('/') {
        let normalized = token
            .trim_end_matches('/')
            .strip_prefix("./")
            .unwrap_or(token.trim_end_matches('/'));
        if let Some(record) = ctx.graph.records().iter().find(|r| r.path == normalized) {
            return Ok((vec![ctx.graph.index_of(record.id.as_str()).unwrap()], notes));
        }
        return Err(unknown_reference(ctx, token, false));
    }

    // Exact recipe id.
    if let Some(idx) = ctx.graph.index_of(token) {
        return Ok((vec![idx], notes));
    }
    // Snapshot alias (`<id>-snapshot` for a `#commit=`-pinned `<id>`): an
    // input spelling only — the resolved record keeps the true id.
    match resolve_snapshot_alias(ctx, token) {
        SnapshotAlias::Resolved(index, note) => {
            notes.push(note);
            return Ok((vec![index], notes));
        }
        SnapshotAlias::Refused(message) => return Err(SelectError::new(message)),
        SnapshotAlias::NotAnAlias => {}
    }
    // Case-variant id: matched and announced.
    let lower = token.to_ascii_lowercase();
    let variants: Vec<usize> = ctx
        .graph
        .records()
        .iter()
        .enumerate()
        .filter(|(_, r)| r.id.as_str().to_ascii_lowercase() == lower)
        .map(|(i, _)| i)
        .collect();
    match variants.len() {
        1 => {
            let id = ctx.graph.record(variants[0]).id.as_str();
            notes.push(format!("case-variant match: '{token}' -> '{id}'"));
            return Ok((variants, notes));
        }
        n if n > 1 => {
            return Err(SelectError::new(format!(
                "ambiguous case-variant reference '{token}' (matches: {})",
                variants
                    .iter()
                    .map(|&i| ctx.graph.record(i).id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )))
        }
        _ => {}
    }
    // Exact pacman package name, split outputs included: announced.
    if let Some(owners) = ctx.db.by_pkgname(token) {
        let indices: Vec<usize> = owners
            .iter()
            .filter_map(|id| ctx.graph.index_of(id.as_str()))
            .collect();
        match indices.len() {
            1 => {
                let id = ctx.graph.record(indices[0]).id.as_str();
                notes.push(format!(
                    "package name '{token}' is an output of recipe '{id}'"
                ));
                return Ok((indices, notes));
            }
            _ => {
                return Err(SelectError::new(format!(
                    "ambiguous package name '{token}' (provided by recipes: {})",
                    owners
                        .iter()
                        .map(|id| id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )))
            }
        }
    }
    Err(unknown_reference(ctx, token, false))
}

/// Build the ordered selection: seeds → consumer expansion (unless leaf) →
/// canonical build order → range filtering. Anchors are 1-based positions in
/// the unfiltered closure listing, exactly what `-Sl` prints.
/// Contract §C: a selection that resolves to zero packages (e.g. a roster
/// group with no members) is a usage error, never a successful no-op. One
/// guard, two call sites: before range filtering and after it.
fn ensure_selection_nonempty(listed: &[(usize, RecipeId)]) -> Result<(), SelectError> {
    if listed.is_empty() {
        return Err(SelectError::new("selection resolved to no packages"));
    }
    Ok(())
}

/// Resolve targets into seeds — the usage preflight's product (unknown
/// refs, empty targets). Split from `SelectionDraft::finish` so a build path
/// can put its §B.10 privilege gate BETWEEN them: an unprivileged run
/// refuses (rc 3) before the §C.4 prompt renders or consumes input, while
/// usage errors still win (§G.1: usage 2 > refusal 3).
pub fn resolve_selection(
    ctx: &Ctx<'_>,
    targets: &[String],
    ranges: &[String],
    leaf: bool,
) -> Result<SelectionDraft, SelectError> {
    if targets.is_empty() {
        return Err(SelectError::new(
            "a range requires a selection to anchor it (name a target or @group)",
        ));
    }
    let mut other_seeds: BTreeSet<usize> = BTreeSet::new();
    let mut app_seeds: BTreeSet<usize> = BTreeSet::new();
    let mut notes: Vec<String> = Vec::new();
    for token in targets {
        let (indices, resolved_notes) = resolve_ref(ctx, token, 0)?;
        // §C.4 / fish-era `test "$g" = app`: ONLY the `@app` group's
        // contribution is prompt-filtered. Positional packages, other groups
        // and sets never prompt — an app member named positionally is not
        // the group's to drop and survives an unchecked row.
        let dest = match token.strip_prefix('@').and_then(Group::from_name) {
            Some(Group::App) => &mut app_seeds,
            _ => &mut other_seeds,
        };
        dest.extend(indices);
        notes.extend(resolved_notes);
    }
    Ok(SelectionDraft {
        other_seeds: other_seeds.into_iter().collect(),
        app_seeds: app_seeds.into_iter().collect(),
        ranges: ranges.to_vec(),
        leaf,
        notes,
    })
}

/// Targets resolved to seeds, before the prompt and expansion.
pub struct SelectionDraft {
    /// Seeds from every target except the `@app` group — untouched by the
    /// prompt.
    other_seeds: Vec<usize>,
    /// The `@app` group's contribution — the prompt's only surface.
    app_seeds: Vec<usize>,
    ranges: Vec<String>,
    leaf: bool,
    notes: Vec<String>,
}

pub fn build_selection(
    ctx: &Ctx<'_>,
    targets: &[String],
    ranges: &[String],
    leaf: bool,
    world: Option<&InstalledWorld>,
) -> Result<Selection, SelectError> {
    resolve_selection(ctx, targets, ranges, leaf)?.finish(ctx, None, world)
}

/// The build paths' selection: the §C.4 prompt engages only when the
/// selection carries an `@app` group contribution AND the caller says the
/// run is interactive (`prompt::interactive`: stdin and stderr terminals, no
/// `CI`, no `--machine`) — an unattended run can never hang on it.
/// App-member seeds render as toggle rows (app-cluster members share one
/// row) and only the confirmed subset seeds the closure; non-app seeds pass
/// through untouched.
pub fn build_selection_for_build(
    ctx: &Ctx<'_>,
    targets: &[String],
    ranges: &[String],
    leaf: bool,
    menu: &mut dyn Write,
    interactive: bool,
    world: Option<&InstalledWorld>,
) -> Result<Selection, SelectError> {
    resolve_selection(ctx, targets, ranges, leaf)?.finish_for_build(ctx, menu, interactive, world)
}

impl SelectionDraft {
    /// Announced substitutions (case-variant ids, package names) — the
    /// resolution output a caller may print before gating or prompting.
    pub fn notes(&self) -> &[String] {
        &self.notes
    }

    /// Finish with the §C.4 prompt when stdin is a terminal (fish-era
    /// `test -t 0` rule); a piped run takes the whole `@app` contribution.
    pub fn finish_for_build(
        self,
        ctx: &Ctx<'_>,
        menu: &mut dyn Write,
        interactive: bool,
        world: Option<&InstalledWorld>,
    ) -> Result<Selection, SelectError> {
        if interactive {
            let stdin = std::io::stdin();
            self.finish(ctx, Some((menu, &mut stdin.lock())), world)
        } else {
            self.finish(ctx, None, world)
        }
    }

    /// Expand and record the selection. `prompt` filters ONLY the `@app`
    /// contribution (§C.4: it is a filter in front of the ordinary
    /// pipeline); the anchor space stays the UNFILTERED closure — a
    /// filtered run's rows keep their listing positions (gaps intended and
    /// honest, owner directive 2026-10-08: anchors never renumber).
    pub fn finish(
        self,
        ctx: &Ctx<'_>,
        prompt: Option<(&mut dyn Write, &mut dyn BufRead)>,
        world: Option<&InstalledWorld>,
    ) -> Result<Selection, SelectError> {
        let SelectionDraft {
            other_seeds,
            mut app_seeds,
            ranges,
            leaf,
            mut notes,
        } = self;

        let unfiltered: Vec<usize> = other_seeds
            .iter()
            .copied()
            .chain(app_seeds.iter().copied())
            .collect();
        let anchor_of: HashMap<usize, usize> = closure_of(ctx, &unfiltered, leaf, world)
            .members
            .into_iter()
            .enumerate()
            .map(|(pos, idx)| (idx, pos + 1))
            .collect();
        let closure_size = anchor_of.len();

        if let Some((menu, input)) = prompt {
            if !app_seeds.is_empty() {
                app_seeds = prompt_filter_app_seeds(ctx, &app_seeds, menu, input)?;
            }
        }

        let mut merged: BTreeSet<usize> = other_seeds.iter().copied().collect();
        merged.extend(app_seeds);
        let seed_vec: Vec<usize> = merged.into_iter().collect();

        let Closure { members, skipped } = closure_of(ctx, &seed_vec, leaf, world);
        let closure: Vec<usize> = members;
        let expansion_skipped: Vec<RecipeId> = skipped
            .iter()
            .map(|&idx| ctx.graph.record(idx).id.clone())
            .collect();
        let seed_set: BTreeSet<usize> = seed_vec.iter().copied().collect();
        // Expansion is counted over the rows the selection ENDS UP carrying,
        // so it is derived after the range filter below (a range slices the
        // expanded listing, §C.3). `closure` keeps the graph index beside the
        // anchor and id for exactly that measurement.
        let closure_rows: Vec<(usize, usize, RecipeId)> = closure
            .iter()
            .map(|&idx| (anchor_of[&idx], idx, ctx.graph.record(idx).id.clone()))
            .collect();
        let listed: Vec<(usize, RecipeId)> = closure_rows
            .iter()
            .map(|(anchor, _, id)| (*anchor, id.clone()))
            .collect();

        ensure_selection_nonempty(&listed)?;

        if ranges.is_empty() {
            return Ok(Selection {
                listed,
                closure_size,
                expansion_added: closure_rows
                    .iter()
                    .filter(|(_, idx, _)| !seed_set.contains(idx))
                    .count(),
                notes,
                leaf,
                prerequisites_added: Vec::new(),
                expansion_skipped,
            });
        }

        // Range filtering over the anchors (contract §C.3) — the anchor
        // space is the UNFILTERED closure, so the bounds check sees it too.
        let total = closure_size as u32;
        let mut chosen: BTreeSet<u32> = BTreeSet::new();
        for token in &ranges {
            let spec = parse_range(token)?;
            let start = spec.start.unwrap_or(1);
            let end = spec.end.unwrap_or(total);
            if start > total || end < 1 {
                return Err(SelectError::new(format!(
                    "range {token} is outside the {total}-package selection (valid: 1..{total})"
                )));
            }
            if start > end {
                return Err(SelectError::new(format!(
                    "range {token} is empty — the start is past the end"
                )));
            }
            // A clamp is an ANSWER, not a silent adjustment: the operator
            // asked for rows the selection does not have, and a range that
            // quietly shrank reads as if it had matched exactly.
            if spec.end.is_some_and(|end| end > total) {
                notes.push(format!(
                    "range {token} ends past the {total}-package selection — clamped to {total}"
                ));
            }
            if spec.start == Some(0) {
                notes.push(format!("range {token} starts below 1 — clamped to 1"));
            }
            let start = start.max(1);
            let end = end.min(total);
            for i in start..=end {
                chosen.insert(i);
            }
        }
        let kept: Vec<(usize, usize, RecipeId)> = closure_rows
            .into_iter()
            .filter(|(anchor, _, _)| chosen.contains(&(*anchor as u32)))
            .collect();
        let listed: Vec<(usize, RecipeId)> = kept
            .iter()
            .map(|(anchor, _, id)| (*anchor, id.clone()))
            .collect();
        ensure_selection_nonempty(&listed)?;
        // The expansion the REMAINING rows account for, never the pre-range
        // closure's: `added=N of=M` must describe the plan beside it (§C.3's
        // "ranges index the selection after expansion" — a sliced closure is
        // no longer an expansion of the request).
        let expansion_added = kept
            .iter()
            .filter(|(_, idx, _)| !seed_set.contains(idx))
            .count();
        Ok(Selection {
            listed,
            closure_size,
            expansion_added,
            notes,
            leaf,
            prerequisites_added: Vec::new(),
            expansion_skipped,
        })
    }
}

/// The consumer expansion over one seed set, and the rows it left out.
struct Closure {
    /// Seeds plus the consumers the installed world contains, canonical
    /// build order (§C.3).
    members: Vec<usize>,
    /// Consumers reachable from the seeds that the installed world does not
    /// contain, canonical build order. They join nothing and gate nothing
    /// (`-Sl` names them).
    skipped: Vec<usize>,
}

/// §C.3's one expansion site. A recipe installed nowhere owns no files, so
/// it cannot link against a moved soname, cannot break, and must not be
/// built (nor have its build prerequisites installed) on the strength of an
/// expansion (`AGENTS.md` rule 76). Seeds are always kept — the operator
/// named them. `None` is an unknown/unfiltered world (a verb that has no
/// installed view, or `--leaf`).
fn closure_of(
    ctx: &Ctx<'_>,
    seeds: &[usize],
    leaf: bool,
    world: Option<&InstalledWorld>,
) -> Closure {
    if leaf {
        let mut members = seeds.to_vec();
        members.sort_by_key(|&i| ctx.graph.position(i));
        return Closure {
            members,
            skipped: Vec::new(),
        };
    }
    let reached = ctx.graph.consumer_closure(seeds);
    let Some(world) = world else {
        return Closure {
            members: reached,
            skipped: Vec::new(),
        };
    };
    let seed_set: BTreeSet<usize> = seeds.iter().copied().collect();
    let (members, skipped) = reached.into_iter().partition(|idx| {
        seed_set.contains(idx) || world.contains(ctx.graph.record(*idx).id.as_str())
    });
    Closure { members, skipped }
}

/// §C.4 prompt layer — the `@app` group's contribution, and only that,
/// renders as toggle rows: members sharing an `app-cluster=<name>` tag
/// collapse into ONE row at their first member's build position, and the
/// confirmed subset replaces the contribution. `Abort` refuses with its
/// reason (the single error line, fish parity).
fn prompt_filter_app_seeds(
    ctx: &Ctx<'_>,
    seeds: &[usize],
    menu: &mut dyn Write,
    input: &mut dyn BufRead,
) -> Result<Vec<usize>, SelectError> {
    let mut app_seeds: Vec<usize> = seeds.to_vec();
    app_seeds.sort_by_key(|&idx| ctx.graph.position(idx));

    // Rows in build order; a cluster row appears at its first member.
    let mut rows: Vec<(Option<String>, Vec<usize>)> = Vec::new();
    for &idx in &app_seeds {
        let record = ctx.graph.record(idx);
        let cluster = record.tags.iter().find_map(|tag| match tag {
            Tag::AppCluster(name) => Some(name.clone()),
            _ => None,
        });
        match cluster.as_deref().and_then(|name| {
            rows.iter()
                .position(|(row, _)| row.as_deref() == Some(name))
        }) {
            Some(row) => rows[row].1.push(idx),
            None => rows.push((cluster, vec![idx])),
        }
    }
    let prompt_rows: Vec<AppRow> = rows
        .into_iter()
        .map(|(cluster, members)| {
            let ids: Vec<String> = members
                .iter()
                .map(|&idx| ctx.graph.record(idx).id.to_string())
                .collect();
            let label = match cluster {
                Some(name) => format!("{name} [{}]", ids.join(" ")),
                None => ids[0].clone(),
            };
            AppRow {
                label,
                members: ids,
            }
        })
        .collect();

    match prompt::prompt_app_selection(&prompt_rows, menu, input) {
        Ok(PromptOutcome::All) => Ok(app_seeds),
        Ok(PromptOutcome::Picked(ids)) => {
            let chosen: std::collections::HashSet<&str> = ids.iter().map(String::as_str).collect();
            Ok(app_seeds
                .iter()
                .copied()
                .filter(|&idx| chosen.contains(ctx.graph.record(idx).id.as_str()))
                .collect())
        }
        Ok(PromptOutcome::Abort(reason)) => Err(SelectError::declined(reason)),
        Err(error) => Err(SelectError::new(format!("app selection aborted ({error})"))),
    }
}

/// The whole-set listing (`-Sl` with no selection): every recipe in
/// canonical build order, anchors 1..=N.
pub fn whole_set_listing(ctx: &Ctx<'_>) -> Vec<(usize, RecipeId)> {
    ctx.graph
        .order()
        .iter()
        .enumerate()
        .map(|(pos, &idx)| (pos + 1, ctx.graph.record(idx).id.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_parse_and_refuse_malformed_shapes() {
        assert_eq!(
            parse_range("22..38").unwrap(),
            RangeSpec {
                start: Some(22),
                end: Some(38)
            }
        );
        assert_eq!(
            parse_range("22..").unwrap(),
            RangeSpec {
                start: Some(22),
                end: None
            }
        );
        assert_eq!(
            parse_range("..15").unwrap(),
            RangeSpec {
                start: None,
                end: Some(15)
            }
        );
        for bad in ["..", "22...38", "a..b", "22", "22..38x", "1..2..3"] {
            assert!(parse_range(bad).is_err(), "{bad} must be refused");
        }
    }

    #[test]
    fn edit_distance_ranks_typos() {
        assert_eq!(edit_distance("mesa", "mesa"), 0);
        assert_eq!(edit_distance("mesa", "mesa-git"), 4);
        assert_eq!(edit_distance("kitten", "sitting"), 3);
    }

    #[test]
    fn empty_selection_is_refused() {
        // Contract §C: zero-resolved selections are usage errors. Pinned on
        // the guard, not on a real group's membership (rule 25(j): a group can
        // gain members and must not break this).
        let err = ensure_selection_nonempty(&[]).unwrap_err();
        assert_eq!(err.to_string(), "selection resolved to no packages");
        assert!(ensure_selection_nonempty(&[(1, RecipeId::new("zstd-git").unwrap())]).is_ok());
    }

    #[test]
    fn load_user_sets_refuses_corrupt_kv_store() {
        let dir = std::env::temp_dir().join(format!(
            "gsa-cli-kv-corrupt-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("kv")).unwrap();
        std::fs::write(dir.join("kv/kv.jsonl"), "{corrupt\n").unwrap();
        let err = load_user_sets_at(Some(dir.to_str().unwrap())).unwrap_err();
        assert!(
            matches!(&err, UserSetsError::Broken(message) if message.contains("key-value store")),
            "a corrupt kv store is BROKEN (rc 3), not a usage error: {err}",
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
