//! Human renderings for the read-only command surface.
//!
//! The machine rendering of the run record lives in `gsa-model` (its
//! grammar), the plan's prose summary lives here; the live-run view is the
//! streaming dashboard line per supervisor event (ADR 0003: one record,
//! three renderings — dashboard events, prose summary, machine block).

use std::borrow::Cow;
use std::path::Path;

use gsa_model::{Decision, Group, RecipeId, RowStatus, RunRecord};
use gsa_recipe::{MetaSource, RecipeMeta, SourceKind};
use gsa_sched::supervisor::SupEvent;

use crate::output::{self, human_line, kv_line, squash, Level, Line};
use crate::select::{Ctx, SelectError};
use crate::style::{self, Role};

/// The spellings that mean "there is no value". They are dimmed so absence
/// reads as absence instead of competing with data.
fn is_absent(value: &str) -> bool {
    matches!(
        value,
        "(none)"
            | "(scan)"
            | "(not installed)"
            | "(no side-car row)"
            | "(dynamic)"
            | "(unreadable)"
    )
}

/// `1.0-1` and `0:1.0-1` are the same version: normalise both to
/// `epoch:pkgver-pkgrel` before comparing.
fn same_version(left: &str, right: &str) -> bool {
    let full = |version: &str| {
        if version.split(':').count() > 1 {
            version.to_string()
        } else {
            format!("0:{version}")
        }
    };
    full(left) == full(right)
}

fn join_list(values: &[String]) -> String {
    if values.is_empty() {
        "(none)".to_string()
    } else {
        values.join(", ")
    }
}

/// Wrap `text` so no line exceeds `width` VISIBLE columns: the first line
/// starts at column `start_column`, continuations at `indent`. Words break on
/// spaces; a single token that cannot fit on a line of its own is SPLIT, so a
/// long URL or a `name::url` override never overflows the terminal.
fn wrap_at(text: &str, start_column: usize, width: usize, indent: usize) -> String {
    // Progress is the invariant: every line keeps at least one usable column.
    // A continuation indent that consumed the whole width (a `-Qi` on a
    // 20-column terminal: width == indent == 20, room == 0) let the loop emit
    // a newline plus indent and re-queue the SAME word forever — a hang that
    // grew memory ~240 MB/s and reached 16 GB in a minute
    // (blind-review 2026-11-11, locale-terminal).
    let width = width.max(1);
    let indent = indent.min(width - 1);
    let mut out = String::with_capacity(text.len() + 8);
    let mut column = start_column;
    let mut first = true;
    let mut rest = text.to_string();
    while !rest.is_empty() {
        let (word, tail) = match rest.find(' ') {
            Some(split) => {
                let word = rest[..split].to_string();
                let tail = rest[split + 1..].to_string();
                (word, tail)
            }
            None => (std::mem::take(&mut rest), String::new()),
        };
        rest = tail;
        if !first && column + 1 + style::visible_width(&word) > width {
            out.push('\n');
            out.push_str(&" ".repeat(indent));
            column = indent;
            first = true;
        }
        if !first {
            out.push(' ');
            column += 1;
        }
        let room = width.saturating_sub(column);
        if room == 0 {
            // The label alone fills the line: start the value on the next.
            out.push('\n');
            out.push_str(&" ".repeat(indent));
            column = indent;
            first = true;
            rest = if rest.is_empty() {
                word
            } else {
                format!("{word} {rest}")
            };
            continue;
        }
        if style::visible_width(&word) > room {
            // The token cannot fit on this line: keep what fits, carry the
            // rest to the next one (a URL has no spaces to break on).
            let (head, back) = style::split_visible(&word, room);
            out.push_str(&head);
            out.push('\n');
            out.push_str(&" ".repeat(indent));
            column = indent;
            first = true;
            rest = if rest.is_empty() {
                back
            } else {
                format!("{back} {rest}")
            };
            continue;
        }
        column += style::visible_width(&word);
        out.push_str(&word);
        first = false;
    }
    out
}

/// A row's STATE as one role — the streaming event and the run summary ask
/// the same question, so they cannot disagree (rule 75). The word and glyph
/// stay in the text: colour is the second cue, never the first.
fn outcome_line(status: RowStatus, text: &str) -> String {
    match status {
        RowStatus::Failed => human_line(Line::Error, text),
        RowStatus::Deferred | RowStatus::Interrupted | RowStatus::Parked => {
            human_line(Line::Warning, text)
        }
        RowStatus::NeverStarted | RowStatus::Succeeded => text.to_owned(),
    }
}

/// One `-Qi` row. The label is dim so the eye runs down the values; the
/// several "no value" spellings are dim too. `width` is the wrap budget of
/// the human rendering (`None`: no wrapping, so a captured `-Qi` stays
/// byte-identical); the caller probes it once per block, never per field.
fn field_w(label: &str, value: &str, width: Option<usize>) -> String {
    field_role(label, value, None, width)
}

/// The label cell's column budget (see [`field_role`]): 18 at a comfortable
/// width, half the terminal when narrow, never below 8.
fn field_label_cols(width: Option<usize>) -> usize {
    const COMFORTABLE: usize = 18;
    const FLOOR: usize = 8;
    match width {
        Some(width) => COMFORTABLE.min(width / 2).max(FLOOR),
        None => COMFORTABLE,
    }
}

/// [`field_w`] with an explicit role for the value (the two identity rows are
/// bold, and the version warns when it moves). The RAW text comes in and is
/// sanitised here, before any painting: a caller must never pre-paint, or an
/// engine escape sequence and an injected one would be indistinguishable.
fn field_role(label: &str, value: &str, role: Option<Role>, width: Option<usize>) -> String {
    // The label cell keeps its 18-column alignment at comfortable widths and
    // SHRINKS with a narrow terminal (floor 8): a fixed 18-column cell at a
    // 20-column terminal left zero columns for the value, so `Name : foo`
    // could never share a line. A label longer than the cell is still cut —
    // the colon must stay on the label's own line.
    let cols = field_label_cols(width);
    let padded = format!("{label:<cols$}");
    let cell_text: String = padded.chars().take(cols).collect();
    let label_cell = style::styled(Role::Dim, cell_text);
    let start = style::visible_width(&label_cell) + 2;
    if value.is_empty() {
        return format!("{label_cell}:");
    }
    // Values are DATA (recipe metadata, DB text): a control character or a
    // CR in them must never repaint the terminal or split the line — and the
    // machine channel must never carry an escape byte at all.
    let clean = style::sanitize_data(value);
    let clean = clean.as_str();
    if clean.is_empty() {
        // The value was nothing BUT control characters: an empty value reads
        // as absence rather than a blank cell.
        return format!("{label_cell}: {}", style::paint(Role::Dim, "(none)"));
    }
    // Absence is dim; everything else stays plain (a bold 20-item dependency
    // list is noise) unless the caller names a role.
    let painted = match role {
        Some(role) => style::paint(role, clean),
        None if is_absent(clean) => style::paint(Role::Dim, clean),
        None => Cow::Borrowed(clean),
    };
    let mut out = String::with_capacity(label_cell.len() + painted.len() + 2);
    out.push_str(&label_cell);
    out.push_str(": ");
    match width {
        Some(width) if start + style::visible_width(&painted) > width => {
            // The value column is 20 wide; the continuation indent is too,
            // but only while the terminal can afford it. Aligning under the
            // value at a 20-column terminal would leave one column per line
            // (one character, one line at a time); half the width keeps the
            // wrapped field readable (blind-review 2026-11-11).
            out.push_str(&wrap_at(&painted, start, width, width.min(20) / 2));
        }
        _ => out.push_str(&painted),
    }
    out
}

/// The tooling data channel (contract §B.3 `-Qt`): one resolved record per
/// line, `id|path|groups|edges|tags`, no header — the line count is the
/// record count.
pub fn render_topology_channel(ctx: &Ctx<'_>) -> String {
    let mut out = String::new();
    for record in ctx.graph.records() {
        out.push_str(&record.wire());
        out.push('\n');
    }
    out
}

/// The ordered selection listing (`-Sl`/`-Bl`), fish-engine shape: heading,
/// anchored rows, and the footer that says what the indices address — plus
/// the §C.3 additions a RUN of the same argv makes (R2-juno-5). The listing
/// is the only surface an operator has before a run, so showing the selection
/// as given while the run fetches or builds thirty-three more packages is a
/// plan/run disagreement: the listing carries the additions and says so.
pub fn render_listing_with(
    ctx: &Ctx<'_>,
    listed: &[(usize, RecipeId)],
    whole_set: bool,
    added: &[RecipeId],
    skipped: &[RecipeId],
) -> String {
    let mut out = String::new();
    if whole_set {
        out.push_str("All packages in build order:\n");
    } else {
        out.push_str(&format!(
            "Selected packages in build order ({}):\n",
            listed.len()
        ));
    }
    out.push('\n');
    for (anchor, id) in listed {
        // The index is dim; the id stays plain so a copy is clean.
        let index = style::styled(Role::Dim, format!("{anchor:>4}"));
        out.push_str(&format!("{index}. {id}\n"));
    }
    out.push('\n');
    if whole_set {
        out.push_str("Groups:\n");
        // One fixed name cell plus a right-aligned count: `build-tools:` is
        // exactly 12 characters, so the old `{:<12}{}` collided there.
        for group in Group::ROSTER {
            let count = ctx.project.topology.members(group).len();
            let label = style::styled(Role::Accent, format!("{}:", group.as_str()));
            let cell = format!("{count:>4}");
            let cell = if count == 0 {
                style::styled(Role::Dim, cell)
            } else {
                cell
            };
            out.push_str(&format!("  {}{cell} packages\n", style::pad(&label, 13)));
        }
    } else {
        out.push_str("Ranges index this list: e.g. '22..38' selects entries 22-38 above.\n");
        if !added.is_empty() {
            let names: Vec<&str> = added.iter().map(|id| id.as_str()).collect();
            out.push_str(&format!(
                "Also fetches/builds on a run ({} missing build-order prerequisite(s)): {}\n",
                added.len(),
                names.join(" ")
            ));
        }
        // §C.3 amendment 2026-11-20: a consumer the installed world does not
        // contain is not expanded. The listing is the only surface that says
        // so — a run stays silent, and an operator who wants one builds it by
        // naming it.
        if !skipped.is_empty() {
            let names: Vec<&str> = skipped.iter().map(|id| id.as_str()).collect();
            out.push_str(&format!(
                "Not expanded on a run ({} consumer(s) without current GSA ownership): {}\n",
                skipped.len(),
                names.join(" ")
            ));
        }
    }
    out
}

fn tags_line(record: &gsa_model::TopologyRecord) -> String {
    if record.tags.is_empty() {
        "(none)".to_string()
    } else {
        record
            .tags
            .iter()
            .map(|t| t.to_wire())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn edges_line(record: &gsa_model::TopologyRecord) -> String {
    if record.edges.is_empty() {
        "(none)".to_string()
    } else {
        record
            .edges
            .iter()
            .map(|e| e.as_str().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn sources_block(meta: &RecipeMeta, wrap: Option<usize>) -> String {
    let sources = meta.sources();
    if sources.is_empty() {
        return format!("{}\n", field_w("Sources", "(none)", wrap));
    }
    let mut out = format!("{}\n", field_w("Sources", "", wrap));
    for source in sources {
        let label = match source.kind {
            SourceKind::Vcs(kind) => format!("vcs:{}", kind.as_str()),
            SourceKind::Remote => "remote".to_string(),
            SourceKind::Local => "local".to_string(),
        };
        let name = source.name.map(|n| format!("{n}::")).unwrap_or_default();
        let tag = style::styled(Role::Dim, format!("[{label}]"));
        let start_column = 4 + label.chars().count() + 2 + 1 + name.chars().count();
        let location = match wrap {
            Some(width) if start_column + source.location.chars().count() > width => {
                wrap_at(&source.location, start_column, width, 4)
            }
            _ => source.location.clone(),
        };
        out.push_str(&format!("    {tag} {name}{location}\n"));
    }
    out
}

fn record_fields(record: &gsa_model::TopologyRecord) -> Vec<(String, String)> {
    let groups = record
        .groups
        .iter()
        .map(|g| g.as_str().to_string())
        .collect::<Vec<_>>();
    vec![
        ("Recipe-Id".to_string(), record.id.as_str().to_string()),
        ("Recipe-Path".to_string(), record.path.clone()),
        ("Groups".to_string(), join_list(&groups)),
        ("Build-Order-Edges".to_string(), edges_line(record)),
        ("Tags".to_string(), tags_line(record)),
    ]
}

/// `-Qi` (§B.3 + H7/H8, merged): one block per output name — the recipe
/// record the package comes from, the installed record (where one exists),
/// the side-car record (abi-token, subscriptions in/out, retained binpkg
/// instances, VCS baseline), and the topology record. `extra` carries the
/// installed + side-car fields (the query owns their derivation).
/// One `-Qi` field with the block's width policy: the installed-only block
/// renders through this same seam, so its label cell shrinks with a narrow
/// terminal exactly like the recipe block's.
pub(crate) fn info_field(label: &str, value: &str) -> String {
    let width = output::is_human().then(crate::dashboard::terminal_width);
    field_w(label, value, width)
}

pub fn render_package_info(
    ctx: &Ctx<'_>,
    record: &gsa_model::TopologyRecord,
    pkgname: &str,
    version: &str,
    // The installed record's version (`None`: not installed) — passed in,
    // never sniffed out of `extra` by its label spelling.
    installed: Option<&str>,
    extra: &[(String, String)],
) -> String {
    let meta = ctx.db.get(record.id.as_str());
    // One width probe per block (a captured `-Qi` probes none at all).
    let wrap = output::is_human().then(crate::dashboard::terminal_width);
    let f = |label: &str, value: &str| field_w(label, value, wrap);
    let mut out = String::new();
    out.push_str(&field_role("Name", pkgname, Some(Role::Bold), wrap));
    out.push('\n');
    // A recipe version that differs from the INSTALLED one means the next
    // install moves the package; yellow says so without changing a word.
    // The installed record spells the version with its epoch (`0:1.0-1`);
    // the recipe record may omit a zero epoch — compare normalised, or every
    // row would warn (rule 27's `epoch:pkgver` form).
    let version_role = match installed {
        Some(value) if !is_absent(value) && !same_version(value, version) => Role::Warn,
        _ => Role::Bold,
    };
    out.push_str(&field_role("Version", version, Some(version_role), wrap));
    out.push('\n');
    out.push_str(&f(
        "Description",
        meta.as_ref()
            .and_then(|m| m.pkgdesc().ok().flatten())
            .unwrap_or("(none)"),
    ));
    out.push('\n');
    if let Some(meta) = meta.as_ref() {
        // The recipe record (the `-Si` content merged in — H7/H8): the
        // committed `.SRCINFO` fields, the pkgver() scan fact and the
        // sources block.
        let info = meta.srcinfo.as_ref();
        // Without a committed `.SRCINFO` the fields come from the read-only
        // PKGBUILD scan — a literal assignment is answered, a shell-dynamic
        // one is `(dynamic)` (unknown is not absent, rule 71) and a key the
        // PKGBUILD never sets is `(none)`.
        let scan = ctx.db.scan_for(&record.id);
        let scan_failed = scan.is_err();
        let scan = scan.ok();
        let scanned = |key: &str| -> Option<Vec<String>> {
            // An unreadable PKGBUILD is not an absent value (rule 71): the
            // cell says so instead of claiming the recipe declares nothing.
            if scan_failed {
                return Some(vec!["(unreadable)".to_string()]);
            }
            let scan = scan.as_ref()?;
            let dynamic = scan.dynamic.contains(key);
            let literal = match scan.vars.get(key) {
                Some(gsa_recipe::ScanValue::Scalar(text)) => vec![text.clone()],
                Some(gsa_recipe::ScanValue::Array(items)) => items.clone(),
                None => Vec::new(),
            };
            match (literal.is_empty(), dynamic) {
                (true, true) => Some(vec!["(dynamic)".to_string()]),
                (_, true) => {
                    let mut values = literal;
                    values.push("(dynamic)".to_string());
                    Some(values)
                }
                (true, false) => None,
                (false, false) => Some(literal),
            }
        };
        let multi = |key: &str, get: fn(&gsa_recipe::Srcinfo) -> Vec<String>| match info {
            Some(i) => join_list(&get(i)),
            None => scanned(key)
                .map(|items| join_list(&items))
                .unwrap_or_else(|| "(none)".to_string()),
        };
        out.push_str(&f(
            "URL",
            info.and_then(|i| i.url.as_deref())
                .map(str::to_string)
                .or_else(|| scanned("url").map(|items| items.join(", ")))
                .as_deref()
                .unwrap_or("(none)"),
        ));
        out.push('\n');
        out.push_str(&f("Architecture", &multi("arch", |i| i.arch.clone())));
        out.push('\n');
        out.push_str(&f("Licenses", &multi("license", |i| i.license.clone())));
        out.push('\n');
        // Depends On is the OUTPUT's own list where the committed `.SRCINFO`
        // can answer it: the flattened view concatenates every section, so a
        // split recipe's four outputs all printed one union that belonged to
        // none of them (`libportal-gtk3` listed `gtk4` and `qt6-base`, and
        // `glib2-git` listed itself through its sibling's row). The pkgbase
        // section still merges into every output, exactly as makepkg does.
        let per_output_depends = ctx
            .db
            .srcinfo_rows_for(&record.id)
            .map(|rows| rows.deps_of(pkgname));
        out.push_str(&f(
            "Depends On",
            &match per_output_depends {
                Some(deps) => join_list(&deps),
                None => multi("depends", |i| i.depends.clone()),
            },
        ));
        out.push('\n');
        out.push_str(&f(
            "Make Depends On",
            &multi("makedepends", |i| i.makedepends.clone()),
        ));
        out.push('\n');
        out.push_str(&f(
            "Check Depends On",
            &multi("checkdepends", |i| i.checkdepends.clone()),
        ));
        out.push('\n');
        out.push_str(&f(
            "Opt Depends On",
            &multi("optdepends", |i| i.optdepends.clone()),
        ));
        out.push('\n');
        out.push_str(&f("Provides", &multi("provides", |i| i.provides.clone())));
        out.push('\n');
        out.push_str(&f(
            "Conflicts With",
            &multi("conflicts", |i| i.conflicts.clone()),
        ));
        out.push('\n');
        out.push_str(&f("Replaces", &multi("replaces", |i| i.replaces.clone())));
        out.push('\n');
        out.push_str(&f(
            "pkgver() Function",
            // The function table comes from the read-only scan — a fact
            // committed .SRCINFO cannot carry (contract §A.2.3).
            if ctx
                .db
                .scan_for(&record.id)
                .map(|scan| scan.functions.contains("pkgver"))
                .unwrap_or(false)
            {
                "present (version derives at build time)"
            } else {
                "absent"
            },
        ));
        out.push('\n');
        out.push_str(&sources_block(meta, wrap));
    }
    for (label, value) in extra {
        out.push_str(&f(label, value));
        out.push('\n');
    }
    let fields = record_fields(record);
    for (label, value) in &fields {
        out.push_str(&f(label, value));
        out.push('\n');
    }
    out.push_str(&f(
        "Metadata-Source",
        meta.as_ref()
            .map(|m| m.source.as_str())
            .unwrap_or(MetaSource::Scan.as_str()),
    ));
    out.push('\n');
    out
}

/// `-Qg` (H7/H8: the groups query lives in the `-Q` family): groups/sets
/// and their members. No name: the full group roster with counts (contract
/// §B.3) plus any user sets.
pub fn render_groups(ctx: &Ctx<'_>, names: &[String]) -> Result<String, SelectError> {
    let mut out = String::new();
    if names.is_empty() {
        // A fixed name cell and a right-aligned count, so every group's
        // number starts in the same column (the old `{:<12}` collided for
        // `build-tools`, and the counts were ragged).
        let count_cell = |count: usize| {
            let text = format!("{count:>4}");
            if count == 0 {
                style::styled(Role::Dim, text)
            } else {
                text
            }
        };
        for group in Group::ROSTER {
            out.push_str(&format!(
                "{:<13}{} packages\n",
                style::pad(group.as_str(), 13),
                count_cell(ctx.project.topology.members(group).len())
            ));
        }
        for set in &ctx.project.sets {
            out.push_str(&format!(
                "{:<13}{} packages\n",
                style::pad(&set.name, 13),
                count_cell(set.members.len())
            ));
        }
        return Ok(out);
    }
    for raw in names {
        let name = raw.strip_prefix('@').unwrap_or(raw);
        if let Some(group) = Group::from_name(name) {
            let members: Vec<RecipeId> = ctx.project.topology.members(group).to_vec();
            out.push_str(&format!(
                "{} ({}):\n",
                style::styled(Role::Bold, name),
                members.len()
            ));
            for member in members {
                out.push_str(&format!("  {member}\n"));
            }
            continue;
        }
        if let Some(set) = ctx.project.set(name) {
            out.push_str(&format!(
                "{} ({}):\n",
                style::styled(Role::Bold, name),
                set.members.len()
            ));
            for member in &set.members {
                out.push_str(&format!("  {member}\n"));
            }
            continue;
        }
        return Err(match crate::select::nearest_candidates(ctx, raw, true) {
            candidates if candidates.is_empty() => {
                SelectError::new(format!("unknown group or set '{raw}'"))
            }
            candidates => SelectError::new(format!(
                "unknown group or set '{raw}' (nearest candidates: {})",
                candidates.join(", ")
            )),
        });
    }
    Ok(out)
}

/// Prose summary of the plan (one of the record's three renderings).
pub fn render_plan_prose(
    listed: &[(usize, RecipeId)],
    expansion_added: usize,
    closure_size: usize,
    leaf: bool,
    dry_run: bool,
) -> String {
    let mut out = String::new();
    let verb = if dry_run { "dry run" } else { "run" };
    let human = output::is_human();
    if human {
        out.push_str(&format!(
            "Build order ({verb}): {} packages\n",
            style::styled(Role::Bold, listed.len().to_string())
        ));
        if leaf {
            out.push_str(&human_line(
                Line::Note,
                "leaf selection: no consumer expansion (--leaf)",
            ));
            out.push('\n');
        } else if expansion_added > 0 {
            out.push_str(&human_line(
                Line::Note,
                &format!(
                    "consumer expansion added {expansion_added} of the {closure_size} selected packages (--leaf builds only what you named)"
                ),
            ));
            out.push('\n');
        }
    } else {
        out.push_str(&kv_line(
            Level::Info,
            "build-order",
            &[
                ("verb", squash(verb)),
                ("packages", listed.len().to_string()),
            ],
        ));
        out.push('\n');
        if leaf {
            out.push_str(&kv_line(
                Level::Info,
                "selection",
                &[
                    ("expansion", "leaf".to_string()),
                    ("note", "no_consumer_expansion".to_string()),
                ],
            ));
            out.push('\n');
        } else if expansion_added > 0 {
            out.push_str(&kv_line(
                Level::Info,
                "selection",
                &[
                    ("expansion", "consumers".to_string()),
                    ("added", expansion_added.to_string()),
                    ("of", closure_size.to_string()),
                ],
            ));
            out.push('\n');
        }
    }
    out.push('\n');
    for (anchor, id) in listed {
        // The index is dim; the id stays plain so a copy is clean.
        let index = style::styled(Role::Dim, format!("{anchor:>4}"));
        out.push_str(&format!("{index}. {id}\n"));
    }
    out
}

/// The parallelism truth line (budget.rs renders the human prose; the
/// machine mode restates it as leveled kv — same numbers, both worlds).
pub fn parallelism_line(budget: &gsa_sched::budget::Budget) -> String {
    if output::is_human() {
        return format!("{}\n", human_line(Line::Note, &budget.parallelism_line()));
    }
    format!(
        "{}\n",
        kv_line(
            Level::Info,
            "parallelism",
            &[
                ("cpus", budget.threads.to_string()),
                ("mem-gib", budget.memory_gib.to_string()),
                ("intensity", budget.intensity.to_string()),
                ("lanes", budget.lanes.to_string()),
                ("normal-jobs", budget.normal_jobs.to_string()),
                ("core-jobs", budget.core_jobs.to_string()),
            ],
        )
    )
}

/// One streaming dashboard line (contract §H.1: the run record rows in
/// motion). Two vocabularies (owner decision 2026-10-23): the human default
/// is the fish-era readable form (`✓ vtk (3m57s)`); the machine mode is the
/// leveled `LEVEL event k=v` grammar (output::kv_line).
pub fn render_event(event: &SupEvent, ids: &[RecipeId]) -> String {
    let pkg = |index: usize| {
        ids.get(index)
            .map(|id| id.as_str().to_string())
            .unwrap_or_else(|| format!("<{index}>"))
    };
    if output::is_human() {
        return render_event_human(event, &pkg);
    }
    render_event_machine(event, &pkg)
}

/// `3m07s` / `42s` — the fish-era duration shape (`fmt_dur` there).
pub(crate) fn fmt_dur(dur: i64) -> String {
    if dur >= 60 {
        format!("{}m{:02}s", dur / 60, dur % 60)
    } else {
        format!("{dur}s")
    }
}

/// The glyph one archive announcement carries (§L.9: a state keeps its word
/// AND its glyph, so a colour-blind or `NO_COLOR` reader loses nothing).
fn archive_glyph(decision: Decision) -> &'static str {
    match decision {
        Decision::Install => "✓",
        Decision::Skip => "·",
        Decision::Refuse => "✗",
        Decision::Noop => "·",
        Decision::Parked => "⚠",
    }
}

fn render_event_human(event: &SupEvent, pkg: &dyn Fn(usize) -> String) -> String {
    let line = match event {
        SupEvent::Started { index, jobs, core } => {
            let core = if *core { " (core)" } else { "" };
            human_line(
                Line::Step,
                &format!("Building {}{core} -j{jobs}", pkg(*index)),
            )
        }
        SupEvent::Finished { index, row } => {
            let _ = index;
            let rc = row
                .rc
                .map(|rc| rc.to_string())
                .unwrap_or_else(|| "-".to_string());
            let dur = row.dur.map(fmt_dur).unwrap_or_else(|| "-".to_string());
            let line = match row.status {
                RowStatus::Succeeded => format!("✓ {} ({dur})", row.pkg),
                RowStatus::Failed => format!(
                    "✗ {}: BUILD FAILED (rc {rc}, {dur}, {}) — see the run's failed rows for the log",
                    row.pkg, row.reason
                ),
                RowStatus::Parked => format!("⚠ {}: parked ({})", row.pkg, row.reason),
                RowStatus::Deferred => format!("⚠ {}: DEFERRED ({})", row.pkg, row.reason),
                RowStatus::NeverStarted => {
                    format!("· {}: never started ({})", row.pkg, row.reason)
                }
                RowStatus::Interrupted => {
                    format!("⚠ {}: interrupted (rc {rc}, {dur}, {})", row.pkg, row.reason)
                }
            };
            outcome_line(row.status, &line)
        }
        SupEvent::Parked { index, reason } => human_line(
            Line::Warning,
            &format!("⚠ {}: parked ({reason})", pkg(*index)),
        ),
        SupEvent::Signal(sig) => human_line(
            Line::Warning,
            &format!("⚠ signal received ({sig}) — the run is winding down"),
        ),
        SupEvent::Teardown(reason) => human_line(Line::Warning, &format!("⚠ teardown: {reason}")),
        SupEvent::Diagnostic(message) => human_line(Line::Note, message),
        SupEvent::Archive(announcement) => {
            let kind = match announcement.decision {
                Decision::Install => Line::Step,
                Decision::Skip | Decision::Noop => Line::Note,
                Decision::Parked => Line::Warning,
                Decision::Refuse => Line::Error,
            };
            human_line(
                kind,
                &format!(
                    "{} {}",
                    archive_glyph(announcement.decision),
                    announcement.describe()
                ),
            )
        }
        SupEvent::PrefetchWarning(message) => human_line(Line::Warning, &format!("⚠ {message}")),
        // A view heartbeat, never a message (the TTY dashboard redraws on
        // it) — it renders empty in BOTH vocabularies.
        SupEvent::Tick
        | SupEvent::InstallTerminal
        | SupEvent::Activated { .. }
        | SupEvent::Reopened { .. } => return String::new(),
    };
    format!("{line}\n")
}

/// A parked row's `action` (§H.3): the action IS the park's reason, so a
/// deferral cone and a coupled batch never render as a failure cone. An
/// unknown reason falls back to the failure-cone action — the row's own
/// `reason` still carries the text, and a park is never a pass.
fn park_action(reason: &str) -> &'static str {
    match reason {
        "waits-on-deferred" => "waits-on-deferred",
        "coupled-batch" => "coupled-batch",
        _ => "waits-on-failed",
    }
}

fn render_event_machine(event: &SupEvent, pkg: &dyn Fn(usize) -> String) -> String {
    use Level::{Info, Warning};
    let line = match event {
        SupEvent::Started { index, jobs, core } => kv_line(
            Info,
            "lane-start",
            &[
                ("pkg", pkg(*index)),
                ("core", if *core { "1" } else { "0" }.to_string()),
                ("jobs", jobs.to_string()),
            ],
        ),
        SupEvent::Finished { index, row } => {
            let _ = index;
            let rc = row
                .rc
                .map(|rc| rc.to_string())
                .unwrap_or_else(|| "-".to_string());
            let dur = row
                .dur
                .map(|d| d.to_string())
                .unwrap_or_else(|| "-".to_string());
            let (level, name, action) = match row.status {
                RowStatus::Succeeded => (Info, "lane-done", None),
                RowStatus::Failed => (Warning, "lane-failed", Some("inspect-log")),
                RowStatus::Parked => (Warning, "lane-parked", Some(park_action(&row.reason))),
                RowStatus::Deferred => (Warning, "lane-deferred", Some("revisit-deferral")),
                RowStatus::NeverStarted => (Warning, "lane-never-started", Some("rerun")),
                RowStatus::Interrupted => (Warning, "lane-interrupted", Some("rerun")),
            };
            let mut pairs = vec![
                ("pkg", row.pkg.to_string()),
                ("status", squash(&row.status.to_string())),
                ("rc", rc),
                ("dur", dur),
                ("reason", squash(&row.reason)),
            ];
            if let Some(action) = action {
                pairs.push(("action", action.to_string()));
            }
            kv_line(level, name, &pairs)
        }
        SupEvent::Parked { index, reason } => kv_line(
            Warning,
            "lane-parked",
            &[
                ("pkg", pkg(*index)),
                ("reason", squash(reason)),
                ("action", park_action(reason).to_string()),
            ],
        ),
        SupEvent::Signal(sig) => kv_line(Warning, "signal", &[("sig", sig.to_string())]),
        SupEvent::Teardown(reason) => kv_line(
            Warning,
            "teardown",
            &[
                ("reason", squash(reason)),
                ("action", "wait-for-drain".to_string()),
            ],
        ),
        SupEvent::Diagnostic(message) => kv_line(Info, "note", &[("msg", squash(message))]),
        SupEvent::Archive(announcement) => kv_line(
            match announcement.decision {
                Decision::Install => Info,
                Decision::Skip => Info,
                _ => Warning,
            },
            "install",
            &[
                ("decision", announcement.decision.as_str().to_string()),
                ("pkg", squash(&announcement.pkgname)),
                ("version", squash(&announcement.version)),
                ("archive", squash(&announcement.archive)),
                (
                    "reason",
                    if announcement.detail.is_empty() {
                        "-".to_string()
                    } else {
                        squash(&announcement.detail)
                    },
                ),
            ],
        ),
        SupEvent::PrefetchWarning(message) => {
            kv_line(Warning, "prefetch-warning", &[("msg", squash(message))])
        }
        // A view heartbeat, never a message: empty in BOTH vocabularies, so
        // a machine stream gains nothing per tick (early return — the frame
        // below terminates real lines only).
        SupEvent::Tick
        | SupEvent::InstallTerminal
        | SupEvent::Activated { .. }
        | SupEvent::Reopened { .. } => return String::new(),
    };
    format!("{line}\n")
}

/// The prose prefetch-warning section (owner decision 5 / docs/adr/
/// 0004-prefetch-advisory.md): a build run's fetch-ahead advisories, loud
/// but never rows — the lanes remain authoritative and retry at build time.
/// Empty when the run had none.
pub fn render_prefetch_notes(warnings: &[gsa_fetch::verdict::FetchResult]) -> String {
    if warnings.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    if output::is_human() {
        out.push_str(&human_line(
            Line::Note,
            "Lanes retry prefetch failures at build time.",
        ));
        out.push('\n');
        for warning in warnings {
            out.push_str(&human_line(
                Line::Warning,
                &format!("⚠ {} {} {}", warning.pkg, warning.verdict, warning.reason),
            ));
            out.push('\n');
        }
        return out;
    }
    out.push_str(&kv_line(
        Level::Warning,
        "prefetch-summary",
        &[
            ("advisory", "1".to_string()),
            ("note", "lanes_retry_at_build_time".to_string()),
        ],
    ));
    out.push('\n');
    for warning in warnings {
        out.push_str(&kv_line(
            Level::Warning,
            "prefetch",
            &[
                ("pkg", warning.pkg.clone()),
                ("verdict", squash(&warning.verdict.to_string())),
                ("reason", squash(&warning.reason)),
                ("action", "none-lanes-retry".to_string()),
            ],
        ));
        out.push('\n');
    }
    out
}

/// H6 (2026-10-28): the per-package fetch message. The human surface gets
/// the fetch voice — never the shared `<pkg> <verdict> <dur> <reason>` row
/// template the other actions use. A `skipped` verdict already answers
/// through the engine's own `gsa-fetch:` note (its reason prose is
/// engine-owned), so the human line covers the verdicts that were silent or
/// unclear: `ok` (nothing at all was printed for a clean fetch) and `failed`
/// (whose engine notes are attempt detail, never the verdict itself).
/// Machine mode keeps the §D.1 row vocabulary byte-stable.
pub fn fetch_verdict_line(result: &gsa_fetch::verdict::FetchResult, human: bool) -> String {
    use gsa_fetch::verdict::{FetchVerdict, REASON_OK};
    if !human {
        return format!(
            "{} {} {} {}\n",
            result.pkg, result.verdict, result.dur, result.reason
        );
    }
    let what = match result.verdict {
        FetchVerdict::Ok => "fetched and verified",
        FetchVerdict::Failed => "failed",
        // The engine's skip note IS the message (one line per package).
        FetchVerdict::Skipped => return String::new(),
    };
    let line = if result.reason == REASON_OK {
        format!("{}: {what} ({}s)", result.pkg, result.dur)
    } else {
        format!(
            "{}: {what} ({}, {}s)",
            result.pkg, result.reason, result.dur
        )
    };
    if result.verdict == FetchVerdict::Failed {
        format!("{}\n", human_line(Line::Error, &line))
    } else if result.is_warning() {
        format!("{}\n", human_line(Line::Warning, &line))
    } else {
        format!("{line}\n")
    }
}

/// One population's share of a `-Sw` tally: the rows the argv named, or the
/// §C.3 prerequisites a run added (R2-juno-5).
struct PopulationTally<'a> {
    label: &'a str,
    what: &'a str,
    total: usize,
    ok: usize,
    failed: usize,
    skipped: usize,
    deferred: usize,
}

impl<'a> PopulationTally<'a> {
    fn of(
        label: &'a str,
        what: &'a str,
        results: &[gsa_fetch::verdict::FetchResult],
        member: &dyn Fn(&str) -> bool,
    ) -> Self {
        use gsa_fetch::verdict::FetchVerdict;
        let rows: Vec<&gsa_fetch::verdict::FetchResult> =
            results.iter().filter(|r| member(&r.pkg)).collect();
        let of = |verdict| rows.iter().filter(|r| r.verdict == verdict).count();
        PopulationTally {
            label,
            what,
            total: rows.len(),
            ok: of(FetchVerdict::Ok),
            failed: of(FetchVerdict::Failed),
            // The same split as the run-wide line: a routine skip is skipped,
            // an imposed one is deferred.
            skipped: rows
                .iter()
                .filter(|r| {
                    r.verdict == FetchVerdict::Skipped
                        && gsa_fetch::verdict::is_routine_skip(&r.reason)
                })
                .count(),
            deferred: rows
                .iter()
                .filter(|r| {
                    r.verdict == FetchVerdict::Skipped
                        && !gsa_fetch::verdict::is_routine_skip(&r.reason)
                })
                .count(),
        }
    }
}

/// Recovery guidance carried from preparation without changing the machine record.
pub(crate) fn render_diagnosis(diagnosis: &crate::prepare::Diagnosis) -> String {
    format!(
        "{} ({}): {} {}",
        style::sanitize_data(&diagnosis.subject),
        style::sanitize_data(&diagnosis.input),
        style::sanitize_data(&diagnosis.cause),
        diagnosis.next_action,
    )
    .trim_end()
    .to_owned()
}

/// The prose summary of a `-Sw` fetch-only run (§I.4): the verdict tally.
/// The verdict rows above it are the per-package surface; the run record
/// below is the machine rendering of the same outcomes. The tally splits into
/// the NAMED selection and the §C.3 additions a run made on top of it
/// (R2-juno-5: a one-recipe fetch that failed on a transitive prerequisite
/// read as if the operator's own package had failed).
/// `added` is the prerequisite set the selection grew by and `named` the ids
/// the argv actually asked for; the counts are per POPULATION, so
/// `packages=N` is never the only thing on the line.
pub fn render_fetch_prose_with(
    results: &[gsa_fetch::verdict::FetchResult],
    added: &[RecipeId],
    named: &[RecipeId],
    human: bool,
) -> String {
    use gsa_fetch::verdict::FetchVerdict;
    let fetched = results
        .iter()
        .filter(|r| r.verdict == FetchVerdict::Ok)
        .count();
    let failed = results
        .iter()
        .filter(|r| r.verdict == FetchVerdict::Failed)
        .count();
    let skipped = results
        .iter()
        .filter(|r| {
            r.verdict == FetchVerdict::Skipped && gsa_fetch::verdict::is_routine_skip(&r.reason)
        })
        .count();
    // A skip the RUN imposed (`disk-floor`) is a DEFERRAL, not a routine skip:
    // it is the row the run record calls `deferred`, so the tally counts it
    // there and not in `skipped` — otherwise the summary says "skipped 33" for
    // 33 packages a script must retry (R2-juno-6's four renditions of one
    // fact). The word appears only when it is non-zero, so a run without a
    // pause renders the byte-identical old line.
    let deferred = results
        .iter()
        .filter(|r| {
            r.verdict == FetchVerdict::Skipped && !gsa_fetch::verdict::is_routine_skip(&r.reason)
        })
        .count();
    // Per-population counts, so "the run failed" can never be read as "MY
    // package failed" when the failure belongs to a prerequisite the run
    // added (R2-juno-5). A run with no additions renders exactly the old
    // line: the split appears only when there is something to split.
    let tallies = if added.is_empty() {
        Vec::new()
    } else {
        let added_set: std::collections::BTreeSet<&str> =
            added.iter().map(|id| id.as_str()).collect();
        vec![
            PopulationTally::of("named", "from your selection", results, &|pkg| {
                named.iter().any(|id| id.as_str() == pkg)
            }),
            PopulationTally::of(
                "added",
                "added build-order prerequisites",
                results,
                &|pkg| added_set.contains(pkg),
            ),
        ]
    };
    if human {
        let mut out = format!(
            "Fetch run: {} package(s), {fetched} fetched, {failed} failed, {skipped} skipped{}\n",
            results.len(),
            if deferred > 0 {
                format!(", {deferred} deferred by the disk floor")
            } else {
                String::new()
            }
        );
        for PopulationTally {
            label,
            what,
            total,
            ok,
            failed: bad,
            skipped: skip,
            deferred: paused,
        } in &tallies
        {
            out.push_str(&format!(
                "  {label} ({what}): {total} package(s), {ok} fetched, {bad} failed, {skip} skipped{}\n",
                if *paused > 0 {
                    format!(", {paused} deferred")
                } else {
                    String::new()
                }
            ));
        }
        return out;
    }
    let level = if failed > 0 || deferred > 0 {
        Level::Warning
    } else {
        Level::Info
    };
    let mut pairs: Vec<(&str, String)> = vec![
        ("packages", results.len().to_string()),
        ("fetched", fetched.to_string()),
        ("failed", failed.to_string()),
        ("skipped", skipped.to_string()),
    ];
    // Only when it happened: a run with no pause keeps the byte-identical
    // machine row (R2-juno-5's pin), which is what makes adding the key
    // additive rather than a wire change.
    if deferred > 0 {
        pairs.push(("deferred", deferred.to_string()));
    }
    for tally in &tallies {
        pairs.push((tally.label, tally.total.to_string()));
    }
    format!("{}\n", kv_line(level, "fetch-run", &pairs))
}

/// The prose summary (contract §I.4: loud reporting — every failed package
/// with its log path, the full parked cone with each member's park reason
/// and the failure that parked it, every deferred package with its reason).
/// `parked_by` maps each parked package id to the package ids whose event
/// parked it (computed once from the same rows and topology, never here).
/// `qa` appends the install-time QA report surface's `report`-severity
/// findings (contract §E.4) — `None` when the run had no QA surface
/// (build-only and dry runs); the finding lines themselves are computed by
/// `gsa-qa` and never re-derived here.
pub fn render_run_prose(
    record: &RunRecord,
    log_dir: &Path,
    parked_by: &[(String, Vec<String>)],
    qa: Option<&[String]>,
) -> String {
    run_prose(record, log_dir, parked_by, qa, output::is_human())
}

/// The one prose summary in both vocabularies (`human` selects; the mode
/// itself is picked once by [`output::mode`]). Split from
/// [`render_run_prose`] so the human shape is testable without a TTY.
fn run_prose(
    record: &RunRecord,
    log_dir: &Path,
    parked_by: &[(String, Vec<String>)],
    qa: Option<&[String]>,
    human: bool,
) -> String {
    let mut out = String::new();
    let (lanes, normal, core) = match (record.lanes, record.normal_jobs, record.core_jobs) {
        (Some(l), Some(n), Some(c)) => (l.to_string(), n.to_string(), c.to_string()),
        _ => ("-".to_string(), "-".to_string(), "-".to_string()),
    };
    if human {
        // H3 (2026-10-28): the prose summary is the §I.4 loud reporting
        // alone. The lanes/jobs/intensity numbers are answered by the one
        // parallelism line at dispatch and the run record's scalars, the
        // outcome by the package rows below. Separate the summary from
        // the events above with a blank line.
        out.push('\n');
        out.push_str(&human_line(
            Line::Step,
            &format!("Build run: {} package(s)", record.order.len()),
        ));
        out.push('\n');
        out.push('\n');
    } else {
        out.push_str(&kv_line(
            Level::Info,
            "build-run",
            &[
                ("packages", record.order.len().to_string()),
                ("lanes", lanes.clone()),
                ("normal-jobs", normal.clone()),
                ("core-jobs", core.clone()),
                ("intensity", squash(&record.intensity)),
            ],
        ));
        out.push('\n');
    }
    for row in &record.outcomes {
        let rc = row
            .rc
            .map(|rc| rc.to_string())
            .unwrap_or_else(|| "-".to_string());
        let log = log_dir
            .join(format!("{}.log", row.pkg))
            .display()
            .to_string();
        match row.status {
            RowStatus::Failed => {
                if human {
                    out.push_str(&outcome_line(
                        row.status,
                        &format!(
                            "✗ failed: {} (rc {rc}, {}) — log: {log}",
                            row.pkg, row.reason
                        ),
                    ));
                    out.push('\n');
                } else {
                    out.push_str(&kv_line(
                        Level::Warning,
                        "lane-outcome",
                        &[
                            ("pkg", row.pkg.to_string()),
                            ("status", "failed".to_string()),
                            ("rc", rc.clone()),
                            ("reason", squash(&row.reason)),
                            ("action", "inspect-log".to_string()),
                            ("log", log.clone()),
                        ],
                    ));
                    out.push('\n');
                }
            }
            RowStatus::Parked => {
                let by = parked_by
                    .iter()
                    .find(|(pkg, _)| pkg == row.pkg.as_str())
                    .map(|(_, by)| by.clone())
                    .unwrap_or_default();
                let by = if by.is_empty() {
                    "-".to_string()
                } else {
                    by.join(", ")
                };
                if human {
                    out.push_str(&outcome_line(
                        row.status,
                        &format!("⚠ parked: {} ({}) — parked by {by}", row.pkg, row.reason),
                    ));
                    out.push('\n');
                } else {
                    out.push_str(&kv_line(
                        Level::Warning,
                        "lane-outcome",
                        &[
                            ("pkg", row.pkg.to_string()),
                            ("status", "parked".to_string()),
                            ("reason", squash(&row.reason)),
                            ("parked-by", squash(&by)),
                            ("action", park_action(&row.reason).to_string()),
                        ],
                    ));
                    out.push('\n');
                }
            }
            RowStatus::Deferred => {
                if human {
                    out.push_str(&outcome_line(
                        row.status,
                        &format!("⚠ deferred: {} ({})", row.pkg, row.reason),
                    ));
                    out.push('\n');
                } else {
                    out.push_str(&kv_line(
                        Level::Warning,
                        "lane-outcome",
                        &[
                            ("pkg", row.pkg.to_string()),
                            ("status", "deferred".to_string()),
                            ("reason", squash(&row.reason)),
                            ("action", "revisit-deferral".to_string()),
                        ],
                    ));
                    out.push('\n');
                }
            }
            RowStatus::NeverStarted => {
                if human {
                    out.push_str(&outcome_line(
                        row.status,
                        &format!("· never started: {} ({})", row.pkg, row.reason),
                    ));
                    out.push('\n');
                } else {
                    out.push_str(&kv_line(
                        Level::Warning,
                        "lane-outcome",
                        &[
                            ("pkg", row.pkg.to_string()),
                            ("status", "never-started".to_string()),
                            ("reason", squash(&row.reason)),
                            ("action", "rerun".to_string()),
                        ],
                    ));
                    out.push('\n');
                }
            }
            RowStatus::Interrupted => {
                if human {
                    out.push_str(&outcome_line(
                        row.status,
                        &format!("⚠ interrupted: {} (rc {rc}, {})", row.pkg, row.reason),
                    ));
                    out.push('\n');
                } else {
                    out.push_str(&kv_line(
                        Level::Warning,
                        "lane-outcome",
                        &[
                            ("pkg", row.pkg.to_string()),
                            ("status", "interrupted".to_string()),
                            ("rc", rc.clone()),
                            ("reason", squash(&row.reason)),
                            ("action", "rerun".to_string()),
                        ],
                    ));
                    out.push('\n');
                }
            }
            RowStatus::Succeeded => {
                if human {
                    out.push_str(&outcome_line(
                        row.status,
                        &format!("✓ succeeded: {} ({})", row.pkg, row.reason),
                    ));
                    out.push('\n');
                } else {
                    out.push_str(&kv_line(
                        Level::Info,
                        "lane-outcome",
                        &[
                            ("pkg", row.pkg.to_string()),
                            ("status", "succeeded".to_string()),
                            ("reason", squash(&row.reason)),
                        ],
                    ));
                    out.push('\n');
                }
            }
        }
    }
    // The machine stream keeps its `outcome` event (§L.6).
    if !human {
        let (level, action) = match record.outcome.to_string().as_str() {
            "success" | "planned" => (Level::Info, None),
            "deferral" => (Level::Warning, Some("revisit-deferrals")),
            "interrupted" => (Level::Warning, Some("rerun")),
            _ => (Level::Error, Some("inspect-logs")),
        };
        let mut pairs = vec![
            ("status", squash(&record.outcome.to_string())),
            ("rc", record.rc.to_string()),
        ];
        if let Some(action) = action {
            pairs.push(("action", action.to_string()));
        }
        out.push_str(&kv_line(level, "outcome", &pairs));
        out.push('\n');
    }
    // The QA report surface (contract §E.4): report-severity findings
    // appended to the prose summary — additive, prose-only (the §H.2
    // choice recorded in `gsa-qa::report`), never a decision and never a
    // machine row.
    if let Some(findings) = qa {
        if human {
            // Blank-line separation (H3): the QA span is its own section.
            out.push('\n');
            if findings.is_empty() {
                out.push_str("QA report (report-only): clean\n");
            } else {
                out.push_str(&human_line(
                    Line::Warning,
                    &format!("QA report (report-only): {} finding(s)", findings.len()),
                ));
                out.push('\n');
                for line in findings {
                    if let Some(detail) = line.strip_prefix("warning: ") {
                        out.push_str(&human_line(Line::Warning, detail));
                    } else if line.starts_with("QA incomplete:") {
                        out.push_str(&human_line(Line::Warning, line));
                    } else {
                        out.push_str(line);
                    }
                    out.push('\n');
                }
            }
        } else {
            out.push_str(&kv_line(
                Level::Info,
                "qa-report",
                &[
                    ("mode", "report-only".to_string()),
                    ("findings", findings.len().to_string()),
                ],
            ));
            out.push('\n');
            for line in findings {
                out.push_str(&kv_line(
                    Level::Info,
                    "qa-finding",
                    &[("detail", squash(line))],
                ));
                out.push('\n');
            }
        }
    }
    if human {
        // Trailing blank line (H3): the run record block (or the next run's
        // output) never packs against this summary.
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use gsa_model::OutcomeRow;

    use super::*;

    /// The R2-maya-7 archive announcement the vocabulary tests pin: a
    /// transaction that landed.
    fn installed_archive() -> gsa_model::ArchiveAnnouncement {
        gsa_model::ArchiveAnnouncement {
            decision: Decision::Install,
            pkgname: "maya-probe".to_string(),
            version: "0:0.1-1".to_string(),
            archive: "/home/arch/build/pkgs/maya-probe-0.1-1-any.pkg.tar.zst".to_string(),
            detail: String::new(),
        }
    }

    /// The same archive with the checked skip standing down — the case that
    /// used to be indistinguishable from a transaction in the console.
    fn stood_down_archive() -> gsa_model::ArchiveAnnouncement {
        gsa_model::ArchiveAnnouncement {
            decision: Decision::Skip,
            detail: "already-current 0:0.1-1".to_string(),
            ..installed_archive()
        }
    }

    #[test]
    fn the_two_install_announcements_never_read_the_same() {
        // A transaction and a stand-down must differ in BOTH vocabularies:
        // one glyph/word and one `decision=` key (§L.9 — no state signalled
        // by colour alone).
        let pkg = |i: usize| format!("p{i}");
        let installed = render_event_machine(&SupEvent::Archive(installed_archive()), &pkg);
        let skipped = render_event_machine(&SupEvent::Archive(stood_down_archive()), &pkg);
        assert!(installed.contains("decision=install"), "{installed}");
        assert!(skipped.contains("decision=skip"), "{skipped}");
        assert_ne!(installed, skipped);
        // Both name the archive, which is the whole point (the row carried
        // only `ok` before).
        for line in [&installed, &skipped] {
            assert!(line.contains("maya-probe-0.1-1-any.pkg.tar.zst"), "{line}");
        }
        // The human vocabulary keeps a word and a glyph per state.
        let human_installed = render_event_human(&SupEvent::Archive(installed_archive()), &pkg);
        let human_skipped = render_event_human(&SupEvent::Archive(stood_down_archive()), &pkg);
        assert!(human_installed.starts_with(":: ✓"), "{human_installed}");
        assert!(human_skipped.starts_with("--> ·"), "{human_skipped}");
    }

    /// The ≤20-column hang: `width == indent` used to re-queue the same word
    /// forever. The wrapper must terminate and never exceed the width.
    #[test]
    fn wrap_terminates_when_the_indent_fills_the_width() {
        let out = wrap_at("aaaa bbbb cccc dddd", 20, 20, 20);
        assert!(!out.is_empty());
        for line in out.split('\n') {
            assert!(
                style::visible_width(line) <= 20,
                "line wider than the terminal: {line:?}"
            );
        }
        // A single long token, the same degenerate width: still bounded.
        let out = wrap_at(&"x".repeat(50), 20, 20, 20);
        for line in out.split('\n') {
            assert!(style::visible_width(line) <= 20, "{line:?}");
        }
        assert_eq!(out.chars().filter(|c| *c == 'x').count(), 50);
    }

    fn row(
        pkg: &str,
        status: RowStatus,
        rc: Option<i32>,
        dur: Option<i64>,
        reason: &str,
    ) -> OutcomeRow {
        OutcomeRow {
            pkg: RecipeId::new(pkg).unwrap(),
            status,
            rc,
            dur,
            reason: reason.to_string(),
        }
    }

    fn pkg(index: usize) -> String {
        format!("p{index}")
    }

    /// The machine grammar (§L.6 `LEVEL event k=v`) pins EVERY streaming
    /// event exactly — this is the catalog's machine half, byte-stable so a
    /// consumer can parse it. Each line is newline-terminated ONCE.
    #[test]
    fn every_event_has_a_pinned_machine_line() {
        let cases: Vec<(SupEvent, &str)> = vec![
            (
                SupEvent::Started {
                    index: 0,
                    jobs: 2,
                    core: false,
                },
                "INFO lane-start pkg=p0 core=0 jobs=2\n",
            ),
            (
                SupEvent::Started {
                    index: 1,
                    jobs: 4,
                    core: true,
                },
                "INFO lane-start pkg=p1 core=1 jobs=4\n",
            ),
            (
                SupEvent::Finished {
                    index: 0,
                    row: row("vtk", RowStatus::Succeeded, Some(0), Some(12), "ok"),
                },
                "INFO lane-done pkg=vtk status=succeeded rc=0 dur=12 reason=ok\n",
            ),
            (
                SupEvent::Finished {
                    index: 0,
                    row: row("vtk", RowStatus::Failed, Some(1), Some(3), "build-failed"),
                },
                "WARNING lane-failed pkg=vtk status=failed rc=1 dur=3 reason=build-failed action=inspect-log\n",
            ),
            (
                SupEvent::Finished {
                    index: 0,
                    row: row("vtk", RowStatus::Parked, None, None, "waits-on-failed"),
                },
                "WARNING lane-parked pkg=vtk status=parked rc=- dur=- reason=waits-on-failed action=waits-on-failed\n",
            ),
            (
                SupEvent::Finished {
                    index: 0,
                    row: row("vtk", RowStatus::Deferred, None, None, "source-unfetchable"),
                },
                "WARNING lane-deferred pkg=vtk status=deferred rc=- dur=- reason=source-unfetchable action=revisit-deferral\n",
            ),
            (
                SupEvent::Finished {
                    index: 0,
                    row: row("vtk", RowStatus::NeverStarted, None, None, "interrupted-before-start"),
                },
                "WARNING lane-never-started pkg=vtk status=never-started rc=- dur=- reason=interrupted-before-start action=rerun\n",
            ),
            (
                SupEvent::Finished {
                    index: 0,
                    row: row("vtk", RowStatus::Interrupted, Some(130), Some(7), "interrupted-mid-build"),
                },
                "WARNING lane-interrupted pkg=vtk status=interrupted rc=130 dur=7 reason=interrupted-mid-build action=rerun\n",
            ),
            (
                SupEvent::Parked {
                    index: 0,
                    reason: "waits-on-failed".to_string(),
                },
                "WARNING lane-parked pkg=p0 reason=waits-on-failed action=waits-on-failed\n",
            ),
            (SupEvent::Signal(2), "WARNING signal sig=2\n"),
            (
                SupEvent::Teardown("one SIGTERM per lane, shared grace window"),
                "WARNING teardown reason=one_SIGTERM_per_lane,_shared_grace_window action=wait-for-drain\n",
            ),
            (
                SupEvent::Diagnostic("case-variant match: 'OKP' -> 'okp'".to_string()),
                "INFO note msg=case-variant_match:_'OKP'_->_'okp'\n",
            ),
            (
                SupEvent::Archive(installed_archive()),
                "INFO install decision=install pkg=maya-probe version=0:0.1-1 archive=/home/arch/build/pkgs/maya-probe-0.1-1-any.pkg.tar.zst reason=-\n",
            ),
            (
                SupEvent::Archive(stood_down_archive()),
                "INFO install decision=skip pkg=maya-probe version=0:0.1-1 archive=/home/arch/build/pkgs/maya-probe-0.1-1-any.pkg.tar.zst reason=already-current_0:0.1-1\n",
            ),
            (
                SupEvent::PrefetchWarning("prefetch p2: fetch-failed".to_string()),
                "WARNING prefetch-warning msg=prefetch_p2:_fetch-failed\n",
            ),
        ];
        for (event, want) in cases {
            let got = render_event_machine(&event, &pkg);
            assert_eq!(got, want, "machine rendering of {event:?}");
            assert!(
                got.ends_with('\n') && !got.ends_with("\n\n"),
                "one trailing newline, got {got:?}"
            );
        }
        // The view heartbeat is not a message: it renders EMPTY (no line to
        // terminate) so a machine stream gains nothing per tick.
        assert_eq!(render_event_machine(&SupEvent::Tick, &pkg), "");
    }

    /// §H.3: a parked row's `action` IS its park reason — a deferral cone
    /// and a coupled batch used to render as a failure cone because the
    /// action was hardcoded. An unknown reason keeps the failure-cone action
    /// (the row's `reason` still carries the text; a park is never a pass).
    #[test]
    fn parked_actions_follow_the_park_reason() {
        for (reason, action) in [
            ("waits-on-failed", "waits-on-failed"),
            ("waits-on-deferred", "waits-on-deferred"),
            ("coupled-batch", "coupled-batch"),
            ("park-marker-unwritable", "waits-on-failed"),
        ] {
            let finished = SupEvent::Finished {
                index: 0,
                row: row("vtk", RowStatus::Parked, None, None, reason),
            };
            assert_eq!(
                render_event_machine(&finished, &pkg),
                format!(
                    "WARNING lane-parked pkg=vtk status=parked rc=- dur=- reason={reason} action={action}\n"
                ),
                "finished event, reason {reason}"
            );
            let parked = SupEvent::Parked {
                index: 0,
                reason: reason.to_string(),
            };
            assert_eq!(
                render_event_machine(&parked, &pkg),
                format!("WARNING lane-parked pkg=p0 reason={reason} action={action}\n"),
                "park event, reason {reason}"
            );
        }
        // The prose summary's machine half derives it from the row too.
        let mut rec = prose_record();
        rec.outcome = "deferral".to_string();
        rec.rc = 5;
        rec.outcomes = vec![row(
            "umbriel-git",
            RowStatus::Parked,
            None,
            None,
            "waits-on-deferred",
        )];
        let out = run_prose(
            &rec,
            std::path::Path::new("/var/lib/gsa/logs"),
            &[],
            None,
            false,
        );
        assert!(
            out.contains(
                "status=parked reason=waits-on-deferred parked-by=- action=waits-on-deferred"
            ),
            "{out}"
        );
    }

    /// The human half of the catalog: every event renders in the readable
    /// default vocabulary (the TTY surface the dashboard draws from).
    #[test]
    fn every_event_has_a_pinned_human_line() {
        let cases: Vec<(SupEvent, &str)> = vec![
            (
                SupEvent::Started {
                    index: 0,
                    jobs: 2,
                    core: false,
                },
                ":: Building p0 -j2\n",
            ),
            (
                SupEvent::Started {
                    index: 1,
                    jobs: 4,
                    core: true,
                },
                ":: Building p1 (core) -j4\n",
            ),
            (
                SupEvent::Finished {
                    index: 0,
                    row: row("vtk", RowStatus::Succeeded, Some(0), Some(12), "ok"),
                },
                "✓ vtk (12s)\n",
            ),
            (
                SupEvent::Finished {
                    index: 0,
                    row: row("vtk", RowStatus::Succeeded, None, Some(125), "ok"),
                },
                "✓ vtk (2m05s)\n",
            ),
            (
                SupEvent::Finished {
                    index: 0,
                    row: row("vtk", RowStatus::Failed, Some(1), Some(3), "build-failed"),
                },
                "error: ✗ vtk: BUILD FAILED (rc 1, 3s, build-failed) — see the run's failed rows for the log\n",
            ),
            (
                SupEvent::Finished {
                    index: 0,
                    row: row("vtk", RowStatus::Parked, None, None, "waits-on-failed"),
                },
                "warning: ⚠ vtk: parked (waits-on-failed)\n",
            ),
            (
                SupEvent::Finished {
                    index: 0,
                    row: row("vtk", RowStatus::Deferred, None, None, "source-unfetchable"),
                },
                "warning: ⚠ vtk: DEFERRED (source-unfetchable)\n",
            ),
            (
                SupEvent::Finished {
                    index: 0,
                    row: row("vtk", RowStatus::NeverStarted, None, None, "interrupted-before-start"),
                },
                "· vtk: never started (interrupted-before-start)\n",
            ),
            (
                SupEvent::Finished {
                    index: 0,
                    row: row("vtk", RowStatus::Interrupted, Some(130), Some(7), "interrupted-mid-build"),
                },
                "warning: ⚠ vtk: interrupted (rc 130, 7s, interrupted-mid-build)\n",
            ),
            (
                SupEvent::Parked {
                    index: 0,
                    reason: "waits-on-failed".to_string(),
                },
                "warning: ⚠ p0: parked (waits-on-failed)\n",
            ),
            (
                SupEvent::Signal(2),
                "warning: ⚠ signal received (2) — the run is winding down\n",
            ),
            (
                SupEvent::Teardown("one SIGTERM per lane, shared grace window"),
                "warning: ⚠ teardown: one SIGTERM per lane, shared grace window\n",
            ),
            (
                SupEvent::Diagnostic("case-variant match: 'OKP' -> 'okp'".to_string()),
                "--> case-variant match: 'OKP' -> 'okp'\n",
            ),
            (
                SupEvent::Archive(installed_archive()),
                ":: ✓ install maya-probe 0:0.1-1 /home/arch/build/pkgs/maya-probe-0.1-1-any.pkg.tar.zst\n",
            ),
            (
                SupEvent::Archive(stood_down_archive()),
                "--> · skip maya-probe 0:0.1-1 /home/arch/build/pkgs/maya-probe-0.1-1-any.pkg.tar.zst (already-current 0:0.1-1)\n",
            ),
            (
                SupEvent::PrefetchWarning("prefetch p2: fetch-failed".to_string()),
                "warning: ⚠ prefetch p2: fetch-failed\n",
            ),
        ];
        for (event, want) in cases {
            let got = render_event_human(&event, &pkg);
            assert_eq!(got, want, "human rendering of {event:?}");
            assert!(
                got.ends_with('\n') && !got.ends_with("\n\n"),
                "one trailing newline, got {got:?}"
            );
        }
        // The view heartbeat is not a message here either (the TTY
        // dashboard consumes it directly).
        assert_eq!(render_event_human(&SupEvent::Tick, &pkg), "");
    }

    fn prose_record() -> RunRecord {
        RunRecord {
            selection_source: "sets=umbriel-git leaf=no range=-".to_string(),
            order: vec![RecipeId::new("umbriel-git").unwrap()],
            lanes: Some(1),
            normal_jobs: Some(7),
            core_jobs: Some(4),
            intensity: "xhigh".to_string(),
            outcome: "interrupted".to_string(),
            rc: 130,
            dry_run: false,
            prefetch_warnings: None,
            stamp: gsa_model::RecordStamp::default(),
            plan: Vec::new(),
            outcomes: vec![row(
                "umbriel-git",
                RowStatus::Interrupted,
                Some(143),
                Some(2),
                "interrupted-mid-build",
            )],
            continuation: gsa_model::Continuation {
                command: "gsa -S umbriel-git".to_string(),
                remaining: vec![RecipeId::new("umbriel-git").unwrap()],
                not_mirrored: Vec::new(),
                env_required: Vec::new(),
            },
        }
    }

    /// H3 (2026-10-28) — the human summary carries the §I.4 loud reporting
    /// alone: the lanes/jobs/intensity/outcome scalars the parallelism line
    /// and the run record already answer are gone, and sections are
    /// separated by blank lines so nothing packs together. Byte-pinned: the
    /// human surface is a shape fixtures cannot see (a capture is machine
    /// mode), so this test is its pin.
    #[test]
    fn human_prose_dedupes_and_separates_sections() {
        let log_dir = std::path::Path::new("/var/lib/gsa/logs");
        let out = run_prose(&prose_record(), log_dir, &[], None, true);
        assert_eq!(
            out,
            "\n:: Build run: 1 package(s)\n\n\
             warning: ⚠ interrupted: umbriel-git (rc 143, interrupted-mid-build)\n\n"
        );
        // The QA report surface is its own section (§E.4).
        let out = run_prose(&prose_record(), log_dir, &[], Some(&[]), true);
        assert_eq!(
            out,
            "\n:: Build run: 1 package(s)\n\n\
             warning: ⚠ interrupted: umbriel-git (rc 143, interrupted-mid-build)\n\n\
             QA report (report-only): clean\n\n"
        );
    }

    /// The machine stream is NOT deduped (its grammar is pinned, §L.6) —
    /// guard the exact `build-run`/`outcome` events through the split.
    #[test]
    fn machine_prose_keeps_its_pinned_events() {
        let out = run_prose(
            &prose_record(),
            std::path::Path::new("/var/lib/gsa/logs"),
            &[],
            None,
            false,
        );
        assert!(out.contains(
            "INFO build-run packages=1 lanes=1 normal-jobs=7 core-jobs=4 intensity=xhigh\n"
        ));
        assert!(out.contains("WARNING outcome status=interrupted rc=130 action=rerun\n"));
    }

    /// H6 (2026-10-28): the per-package fetch message — the human surface
    /// speaks the fetch voice (a skip stays the engine note's single line,
    /// never doubled here), the machine surface keeps the §D.1 verdict row
    /// byte-stable.
    #[test]
    fn fetch_verdict_lines_are_per_action_prose_and_stable_rows() {
        use gsa_fetch::verdict::{FetchResult, FetchVerdict, REASON_OK, REASON_VCS_ONLY};
        let ok = FetchResult::new("mesa-git", FetchVerdict::Ok, 3, REASON_OK).unwrap();
        assert_eq!(
            fetch_verdict_line(&ok, true),
            "mesa-git: fetched and verified (3s)\n"
        );
        assert_eq!(fetch_verdict_line(&ok, false), "mesa-git ok 3 ok\n");
        let retry = FetchResult::new("mesa-git", FetchVerdict::Ok, 5, "retry-ok").unwrap();
        assert_eq!(
            fetch_verdict_line(&retry, true),
            "warning: mesa-git: fetched and verified (retry-ok, 5s)\n"
        );
        let failed = FetchResult::new("mesa-git", FetchVerdict::Failed, 7, "fetch-failed").unwrap();
        assert_eq!(
            fetch_verdict_line(&failed, true),
            "error: mesa-git: failed (fetch-failed, 7s)\n"
        );
        assert_eq!(
            fetch_verdict_line(&failed, false),
            "mesa-git failed 7 fetch-failed\n"
        );
        let skip = FetchResult::new("mesa-git", FetchVerdict::Skipped, 0, REASON_VCS_ONLY).unwrap();
        assert_eq!(fetch_verdict_line(&skip, true), "");
        assert_eq!(
            fetch_verdict_line(&skip, false),
            "mesa-git skipped 0 vcs-only\n"
        );
    }

    /// R2-juno-5: a fetch that failed on a PREREQUISITE the run added must
    /// never read like the operator's own package failed. The tally splits
    /// into the named selection and the added prerequisites, and a run with
    /// no additions keeps the old single-count line.
    #[test]
    fn a_fetch_tally_never_reads_an_added_prerequisites_failure_as_the_selections() {
        use gsa_fetch::verdict::{FetchResult, FetchVerdict, REASON_OK};
        let results = vec![
            FetchResult::new("lib", FetchVerdict::Failed, 0, "verify-failed").unwrap(),
            FetchResult::new("app", FetchVerdict::Ok, 1, REASON_OK).unwrap(),
        ];
        let added = [RecipeId::new("lib").unwrap()];
        let named = [RecipeId::new("app").unwrap()];
        let tallies = [
            PopulationTally::of("named", "from your selection", &results, &|pkg| {
                named.iter().any(|id| id.as_str() == pkg)
            }),
            PopulationTally::of(
                "added",
                "added build-order prerequisites",
                &results,
                &|pkg| added.iter().any(|id| id.as_str() == pkg),
            ),
        ];
        assert_eq!(
            (tallies[0].total, tallies[0].ok, tallies[0].failed),
            (1, 1, 0),
            "the named recipe fetched clean: the run's failure is not its own"
        );
        assert_eq!(
            (tallies[1].total, tallies[1].ok, tallies[1].failed),
            (1, 0, 1),
            "the failure belongs to the added prerequisite"
        );
    }

    /// R2-juno-6: a disk-floor pause is a DEFERRAL, so the tally must count it
    /// there instead of burying it in `skipped` — a script reads `skipped` as
    /// "nothing to fetch" and `deferred` as "retry me". Both the human line
    /// and the machine row are pinned, and a run with no pause must keep the
    /// exact pre-R2-juno-6 text (the key is additive, §L.2).
    #[test]
    fn a_paused_fetch_is_counted_as_deferred_and_absent_from_a_clean_run() {
        use gsa_fetch::verdict::{
            FetchResult, FetchVerdict, REASON_DISK_FLOOR, REASON_OK, REASON_VCS_ONLY,
        };
        let paused = vec![
            FetchResult::new("tcl", FetchVerdict::Skipped, 0, REASON_DISK_FLOOR).unwrap(),
            FetchResult::new("tk", FetchVerdict::Skipped, 0, REASON_DISK_FLOOR).unwrap(),
            FetchResult::new("mesa-git", FetchVerdict::Skipped, 0, REASON_VCS_ONLY).unwrap(),
        ];
        let human = render_fetch_prose_with(&paused, &[], &[], true);
        assert_eq!(
            human,
            "Fetch run: 3 package(s), 0 fetched, 0 failed, 1 skipped, 2 deferred by the disk floor\n",
            "the human tally separates the pause from the routine skip"
        );
        let machine = render_fetch_prose_with(&paused, &[], &[], false);
        assert!(
            machine.contains("skipped=1") && machine.contains("deferred=2"),
            "the machine row counts them apart: {machine}"
        );

        let clean = vec![
            FetchResult::new("mesa-git", FetchVerdict::Skipped, 0, REASON_VCS_ONLY).unwrap(),
            FetchResult::new("app", FetchVerdict::Ok, 1, REASON_OK).unwrap(),
        ];
        assert_eq!(
            render_fetch_prose_with(&clean, &[], &[], true),
            "Fetch run: 2 package(s), 1 fetched, 0 failed, 1 skipped\n",
            "a satisfied floor renders the byte-identical old line"
        );
        let clean_machine = render_fetch_prose_with(&clean, &[], &[], false);
        assert!(
            !clean_machine.contains("deferred"),
            "the key appears only when it happened: {clean_machine}"
        );

        // The per-population tallies carry the same split: a paused PREREQUISITE
        // must land in `deferred`, never in the named selection's `skipped`.
        let added = [RecipeId::new("lib").unwrap()];
        let named = [RecipeId::new("app").unwrap()];
        let mixed = vec![
            FetchResult::new("lib", FetchVerdict::Skipped, 0, REASON_DISK_FLOOR).unwrap(),
            FetchResult::new("app", FetchVerdict::Ok, 1, REASON_OK).unwrap(),
        ];
        let human = render_fetch_prose_with(&mixed, &added, &named, true);
        assert!(
            human.contains(
                "named (from your selection): 1 package(s), 1 fetched, 0 failed, 0 skipped"
            ),
            "the named population fetched clean: {human}"
        );
        assert!(
            human.contains("added (added build-order prerequisites): 1 package(s), 0 fetched, 0 failed, 0 skipped, 1 deferred"),
            "the pause belongs to the added prerequisite: {human}"
        );
        let machine = render_fetch_prose_with(&mixed, &added, &named, false);
        assert!(
            machine.contains("deferred=1"),
            "the machine row carries the run-wide pause: {machine}"
        );
    }
}
