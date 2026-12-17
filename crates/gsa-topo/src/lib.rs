//! Strict loaders for the project's declarative configuration.
//!
//! One topology record per package (`id|path|groups|edges[|tags]`), plus
//! `build-defaults.conf`, `abi-exclusions.conf` and the optional user sets
//! under `config/sets/`. The loader contract is the fish engine's
//! (`build-all.fish:481-710`, docs/plans/plan-native-pm.md §3.3 "verbatim semantics"):
//! ONE malformed record breaks every command and the refusal names the
//! offender and its line. A registry that silently misparses is exactly the
//! silent gap strict loading exists to prevent.
//!
//! The filesystem is reached only through [`RecipeProbe`] (PKGBUILD
//! existence) and [`load_project`], so every parser is unit-testable in
//! memory and fuzz-safe: arbitrary bytes produce a structured error, never a
//! panic.

mod distributed;
pub use distributed::{
    inspect_catalog, read_recipe_declaration, CatalogRecipe, RecipeDeclaration, UpdateMode,
};

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use gsa_model::{Group, RecipeId, Tag, TopologyRecord};

/// A configuration refusal: always names its file, and its line when the
/// offender lives on one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopologyError {
    pub file: String,
    pub line: Option<usize>,
    pub message: String,
}

impl TopologyError {
    fn at(file: &str, line: usize, message: impl Into<String>) -> Self {
        TopologyError {
            file: file.to_string(),
            line: Some(line),
            message: message.into(),
        }
    }

    fn whole(file: &str, message: impl Into<String>) -> Self {
        TopologyError {
            file: file.to_string(),
            line: None,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for TopologyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.line {
            Some(n) => write!(f, "{}:{}: {}", self.file, n, self.message),
            None => write!(f, "{}: {}", self.file, self.message),
        }
    }
}

impl std::error::Error for TopologyError {}

/// Existence check for a record path's `PKGBUILD`, injectable so the strict
/// parsers never need a filesystem to be tested.
pub trait RecipeProbe {
    fn pkgbuild_exists(&self, rel_path: &str) -> bool;
}

/// Production probe: `root/<rel_path>/PKGBUILD` must be a file.
pub struct FsProbe<'a> {
    pub root: &'a Path,
}

impl RecipeProbe for FsProbe<'_> {
    fn pkgbuild_exists(&self, rel_path: &str) -> bool {
        self.root.join(rel_path).join("PKGBUILD").is_file()
    }
}

/// Test probe answering uniformly without touching a filesystem.
pub struct ConstProbe(pub bool);

impl RecipeProbe for ConstProbe {
    fn pkgbuild_exists(&self, _rel_path: &str) -> bool {
        self.0
    }
}

const GROUP_ROSTER: &str = "git,stable,core,misc,app,build-tools";

/// The loaded topology: records in file order plus the indexes the loader
/// validated (unique ids, resolvable build-order edges).
#[derive(Clone, Debug, Default)]
pub struct Topology {
    pub records: Vec<TopologyRecord>,
    by_id: HashMap<String, usize>,
    requirements: BTreeMap<String, distributed::DependencyEdges>,
    group_members: BTreeMap<Group, Vec<RecipeId>>,
}

impl Topology {
    /// Legacy ordering edges have no dependency atoms.
    pub fn requirements(&self, consumer: &str, provider: &str) -> Option<&[String]> {
        self.requirements
            .get(consumer)?
            .get(provider)
            .map(Vec::as_slice)
    }

    /// External resolution appends records and edges to the curated graph.
    pub fn extend_records(&mut self, rows: Vec<TopologyRecord>) -> Result<(), TopologyError> {
        let mut next = Self::from_validated_records(rows, "resolved recipes")?;
        next.requirements = std::mem::take(&mut self.requirements);
        *self = next;
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<&TopologyRecord> {
        self.by_id.get(id).map(|&i| &self.records[i])
    }

    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.by_id.get(id).copied()
    }

    /// Group members in topology record order (never inferred from paths).
    pub fn members(&self, group: Group) -> &[RecipeId] {
        self.group_members
            .get(&group)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// Index records whose paths and per-row fields have already been validated.
    pub fn from_validated_records(
        records: Vec<TopologyRecord>,
        file: &str,
    ) -> Result<Self, TopologyError> {
        let mut topology = Self::default();
        for record in records {
            topology.push_record(record, file)?;
        }
        topology.validate_edge_targets(file)?;
        Ok(topology)
    }

    fn push_record(&mut self, record: TopologyRecord, file: &str) -> Result<(), TopologyError> {
        if self.by_id.contains_key(record.id.as_str()) {
            return Err(duplicate_record(
                file,
                record.source_line,
                record.id.as_str(),
            ));
        }
        for group in &record.groups {
            self.group_members
                .entry(*group)
                .or_default()
                .push(record.id.clone());
        }
        self.by_id.insert(record.id.to_string(), self.records.len());
        self.records.push(record);

        Ok(())
    }

    fn validate_edge_targets(&self, file: &str) -> Result<(), TopologyError> {
        // Deferred pass: every id is now known, so edge targets are validated.
        // An edge names a build-order prerequisite — an unknown target is drift,
        // not a hint to be ignored.
        for record in &self.records {
            for edge in &record.edges {
                if !self.by_id.contains_key(edge.as_str()) {
                    return Err(TopologyError::at(
                        file,
                        record.source_line,
                        format!(
                            "topology record for {} names an unknown build-order edge target: {}",
                            record.id, edge
                        ),
                    ));
                }
            }
        }
        Ok(())
    }
}

fn duplicate_record(file: &str, line: usize, id: &str) -> TopologyError {
    TopologyError::at(
        file,
        line,
        format!("duplicate package id in topology record: {id}"),
    )
}

/// Parse resolved tooling or worker records with full strict-loader semantics.
///
/// Rules, in order (each names the offender and its line):
/// `id|path|groups|edges[|tags]` with 4 or 5 `|`-fields; id charset
/// `A-Za-z0-9._+-`; unique ids; path relative (no leading `/`, no `..`) and
/// its `PKGBUILD` must exist; at least one group from the closed roster, no
/// repeats; edge names unique and every edge target a known record; tags from
/// the closed vocabulary, no repeats, never both `abi=must` and `abi=should`,
/// at most one `app-cluster=<name>`.
pub fn parse_topology(
    content: &str,
    file: &str,
    probe: &dyn RecipeProbe,
) -> Result<Topology, TopologyError> {
    let mut topo = Topology::default();
    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('|').collect();
        if fields.len() < 4 || fields.len() > 5 {
            return Err(TopologyError::at(
                file,
                line_no,
                format!("invalid topology record (expected 'id|path|groups|edges[|tags]'): {line}"),
            ));
        }
        let id = fields[0];
        let recipe_id = RecipeId::new(id).map_err(|_| {
            TopologyError::at(
                file,
                line_no,
                format!("invalid topology record id '{id}' (allowed: A-Za-z0-9._+-): {line}"),
            )
        })?;
        if topo.by_id.contains_key(id) {
            return Err(duplicate_record(file, line_no, id));
        }
        let path = fields[1];
        if path.starts_with('/')
            || path.contains("..")
            || path.is_empty()
            || !probe.pkgbuild_exists(path)
        {
            return Err(TopologyError::at(
                file,
                line_no,
                format!("invalid topology record path for {id}: {line}"),
            ));
        }
        // groups: closed roster, no repeats, at least one member.
        let mut groups: Vec<Group> = Vec::new();
        for grp in fields[2].split(',') {
            if grp.is_empty() {
                continue;
            }
            let Some(group) = Group::from_name(grp) else {
                return Err(TopologyError::at(
                    file,
                    line_no,
                    format!(
                        "unknown group in topology record {id}: {grp} (allowed: {GROUP_ROSTER})"
                    ),
                ));
            };
            if groups.contains(&group) {
                return Err(TopologyError::at(
                    file,
                    line_no,
                    format!("{grp} appears twice in the groups field of topology record {id}"),
                ));
            }
            groups.push(group);
        }
        if groups.is_empty() {
            return Err(TopologyError::at(
                file,
                line_no,
                format!("topology record for {id} names no group (allowed: {GROUP_ROSTER})"),
            ));
        }
        // Groups render in roster order on the data channel (contract §B.3).
        groups.sort_by_key(|g| {
            Group::ROSTER
                .iter()
                .position(|r| r == g)
                .unwrap_or(usize::MAX)
        });
        // edges: empty is valid and deliberate; repeats are drift.
        let mut edges: Vec<RecipeId> = Vec::new();
        for edge in fields[3].split(',') {
            if edge.is_empty() {
                continue;
            }
            if edges.iter().any(|e| e.as_str() == edge) {
                return Err(TopologyError::at(
                    file,
                    line_no,
                    format!("{edge} appears twice in the edges field of topology record {id}"),
                ));
            }
            let Ok(edge_id) = RecipeId::new(edge) else {
                return Err(TopologyError::at(
                    file,
                    line_no,
                    format!(
                        "invalid build-order edge '{edge}' in topology record {id} (allowed: A-Za-z0-9._+-)"
                    ),
                ));
            };
            edges.push(edge_id);
        }
        // tags: closed vocabulary, no repeats; at most one app-cluster; never
        // both abi severities. Unknown tags are refused, not ignored — a
        // typo'd batch tag would silently disable the batch gate.
        let mut tags: Vec<Tag> = Vec::new();
        if fields.len() == 5 {
            for tag in fields[4].split(',') {
                if tag.is_empty() {
                    continue;
                }
                let Some(parsed) = Tag::from_wire(tag) else {
                    return Err(TopologyError::at(
                        file,
                        line_no,
                        format!(
                            "unknown tag in topology record {id}: {tag} (allowed: abi=must,abi=should,abi-rev=<n>,app-cluster=<name>,version-sync=nvchecker,toolchain=gcc|clang)"
                        ),
                    ));
                };
                if tags.contains(&parsed) {
                    return Err(TopologyError::at(
                        file,
                        line_no,
                        format!("{tag} appears twice in the tags field of topology record {id}"),
                    ));
                }
                tags.push(parsed);
            }
            if tags.contains(&Tag::AbiMust) && tags.contains(&Tag::AbiShould) {
                return Err(TopologyError::at(
                    file,
                    line_no,
                    format!("topology record for {id} names both abi=must and abi=should"),
                ));
            }
            if tags
                .iter()
                .filter(|t| matches!(t, Tag::AppCluster(_)))
                .count()
                > 1
            {
                return Err(TopologyError::at(
                    file,
                    line_no,
                    format!("topology record for {id} names more than one app-cluster tag"),
                ));
            }
            // At most one abi-rev override: two revisions would make the
            // derived token ambiguous (the loader refuses, never picks one).
            if tags.iter().filter(|t| matches!(t, Tag::AbiRev(_))).count() > 1 {
                return Err(TopologyError::at(
                    file,
                    line_no,
                    format!("topology record for {id} names more than one abi-rev tag"),
                ));
            }
            // At most one toolchain declaration: two families would make the
            // lane's config ambiguous, and a later edit must not silently win.
            if tags
                .iter()
                .filter(|t| matches!(t, Tag::Toolchain(_)))
                .count()
                > 1
            {
                return Err(TopologyError::at(
                    file,
                    line_no,
                    format!("topology record for {id} names more than one toolchain tag"),
                ));
            }
        }

        let record = TopologyRecord {
            id: recipe_id,
            path: path.to_string(),
            groups,
            edges,
            tags,
            source_line: line_no,
        };
        topo.push_record(record, file)?;
    }
    topo.validate_edge_targets(file)?;
    Ok(topo)
}

/// Runtime defaults (`config/build-defaults.conf`): one `key=value` per line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildDefaults {
    pub lanes: String,
    pub jobs: String,
    pub intensity: String,
    pub memory_per_job_gib: String,
    pub core_memory_per_job_gib: String,
    pub reserved_memory_gib: String,
    /// The recipe store's declared format, as written; the parser refuses a
    /// value above [`STORE_FORMAT_MAX`] and holds the rest to `u32`.
    pub store_format: String,
}

impl Default for BuildDefaults {
    fn default() -> Self {
        BuildDefaults {
            lanes: "auto".to_string(),
            jobs: "auto".to_string(),
            intensity: gsa_model::DEFAULT_INTENSITY.to_string(),
            memory_per_job_gib: "3".to_string(),
            core_memory_per_job_gib: "4".to_string(),
            reserved_memory_gib: "2".to_string(),
            // Absent key = 1: the stores that predate the declaration.
            store_format: "1".to_string(),
        }
    }
}

pub use gsa_model::INTENSITY_LEVELS;

/// The newest recipe-store format this engine build understands. A store may
/// declare anything up to this; above it the engine cannot know what the
/// records mean and must refuse at load time rather than misread them (a split
/// recipe repository can then move ahead of an older engine safely).
pub const STORE_FORMAT_MAX: u32 = 1;

fn store_format_too_new(found: u32) -> String {
    format!(
        "recipe store format {found} needs a newer gsa (this build supports {STORE_FORMAT_MAX}) — run 'sudo pacman -Syu gsa-pm'"
    )
}

/// Parse `config/build-defaults.conf` content. Shape errors and unknown keys
/// break every command naming the offender; values are validated against
/// their vocabulary so a bad value cannot hide until a run misreads it
/// (the fish loader stored raw strings).
pub fn parse_build_defaults(content: &str, file: &str) -> Result<BuildDefaults, TopologyError> {
    let mut defaults = BuildDefaults::default();
    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(TopologyError::at(
                file,
                line_no,
                format!("invalid build defaults line (expected 'key=value'): {line}"),
            ));
        };
        let value = value.trim();
        // The key is trimmed exactly like gsa.conf's loader trims it: the
        // spelling `lanes = 1` is the INI shape an operator writes, and
        // refusing it as an "unknown key" names a problem that is not there.
        let key = key.trim();
        if value.is_empty() {
            return Err(TopologyError::at(
                file,
                line_no,
                format!("empty value in build defaults line: {line}"),
            ));
        }
        let slot = match key {
            "lanes" => &mut defaults.lanes,
            "jobs" => &mut defaults.jobs,
            "intensity" => &mut defaults.intensity,
            "memory_per_job_gib" => &mut defaults.memory_per_job_gib,
            "core_memory_per_job_gib" => &mut defaults.core_memory_per_job_gib,
            "reserved_memory_gib" => &mut defaults.reserved_memory_gib,
            "store_format" => &mut defaults.store_format,
            // Never a silent no-op: the state root has exactly one ladder
            // (contract §J.3) and build-defaults.conf is not on it.
            "state_dir" => {
                let detail = format!(
                    "state_dir is not a build default — set it in gsa.conf (contract §J.3): {line}"
                );
                return Err(TopologyError::at(file, line_no, detail));
            }
            _ => {
                return Err(TopologyError::at(
                    file,
                    line_no,
                    format!("unknown key in build defaults line: {line}"),
                ))
            }
        };
        match key {
            "lanes" | "jobs" => {
                let ok = value == "auto" || value.parse::<u32>().map(|n| n > 0).unwrap_or(false);
                if !ok {
                    return Err(TopologyError::at(
                        file,
                        line_no,
                        format!("invalid value for {key} (expected 'auto' or a positive count): {value}"),
                    ));
                }
            }
            "intensity" => {
                if !INTENSITY_LEVELS.contains(&value) {
                    return Err(TopologyError::at(
                        file,
                        line_no,
                        format!(
                            "invalid value for intensity (expected one of {}): {value}",
                            INTENSITY_LEVELS.join(", ")
                        ),
                    ));
                }
            }
            "memory_per_job_gib" | "core_memory_per_job_gib" | "reserved_memory_gib" => {
                let ok = value
                    .parse::<f64>()
                    .map(|v| v.is_finite() && v > 0.0)
                    .unwrap_or(false);
                if !ok {
                    return Err(TopologyError::at(
                        file,
                        line_no,
                        format!("invalid value for {key} (expected a positive number): {value}"),
                    ));
                }
            }
            // The store-compatibility gate: a store may advance its format,
            // but only an engine that already knows it may read it.
            "store_format" => {
                let Ok(declared) = value.parse::<u32>() else {
                    return Err(TopologyError::at(
                        file,
                        line_no,
                        format!(
                            "invalid value for store_format (expected a non-negative integer): {value}"
                        ),
                    ));
                };
                if declared > STORE_FORMAT_MAX {
                    return Err(TopologyError::at(
                        file,
                        line_no,
                        store_format_too_new(declared),
                    ));
                }
            }
            _ => {}
        }
        *slot = value.to_string();
    }
    Ok(defaults)
}

/// One documented ABI-guard exception (`config/abi-exclusions.conf`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbiExclusion {
    pub id: String,
    pub reason: String,
    pub review_by: String,
    pub line: usize,
}

/// Parse `config/abi-exclusions.conf` content: `id|reason|review-by` per
/// line, strict; the loader validates the shape but does not enforce the
/// review date (the file's own header is the normative format doc).
pub fn parse_abi_exclusions(content: &str, file: &str) -> Result<Vec<AbiExclusion>, TopologyError> {
    let mut out = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('|').collect();
        if fields.len() != 3 {
            return Err(TopologyError::at(
                file,
                line_no,
                "invalid abi-exclusions entry (expected 'id|reason|review-by')",
            ));
        }
        let id = fields[0].trim();
        let reason = fields[1].trim();
        let review_by = fields[2].trim();
        if RecipeId::new(id).is_err() {
            return Err(TopologyError::at(
                file,
                line_no,
                format!("invalid abi-exclusions id '{id}' (allowed: A-Za-z0-9._+-)"),
            ));
        }
        if reason.is_empty() {
            return Err(TopologyError::at(
                file,
                line_no,
                format!("abi-exclusions entry {id} has no reason"),
            ));
        }
        let iso = {
            let parts: Vec<&str> = review_by.split('-').collect();
            parts.len() == 3
                && parts[0].len() == 4
                && parts[1].len() == 2
                && parts[2].len() == 2
                && parts
                    .iter()
                    .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        };
        if !iso {
            return Err(TopologyError::at(
                file,
                line_no,
                format!("abi-exclusions entry {id} has no ISO review-by date"),
            ));
        }
        if seen.iter().any(|s| s == id) {
            return Err(TopologyError::at(
                file,
                line_no,
                format!("duplicate abi-exclusions id: {id}"),
            ));
        }
        seen.push(id.to_string());
        out.push(AbiExclusion {
            id: id.to_string(),
            reason: reason.to_string(),
            review_by: review_by.to_string(),
            line: line_no,
        });
    }
    Ok(out)
}

/// A user set (`config/sets/<name>`): a named selection sharing the `@`
/// namespace with groups (contract §C.2). Members are reference strings
/// resolved by the selection layer, which names the set when one is a typo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserSet {
    pub name: String,
    pub members: Vec<String>,
}

/// Parse one set file's content. Refs are kept verbatim (one per line).
pub fn parse_set_file(name: &str, content: &str, file: &str) -> Result<UserSet, TopologyError> {
    if RecipeId::new(name).is_err() {
        return Err(TopologyError::whole(
            file,
            format!("invalid set name '{name}' (allowed: A-Za-z0-9._+-)"),
        ));
    }
    let mut members = Vec::new();
    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.contains(|c: char| c.is_control()) {
            return Err(TopologyError::at(
                file,
                line_no,
                "control character in set member reference".to_string(),
            ));
        }
        members.push(line.to_string());
    }
    Ok(UserSet {
        name: name.to_string(),
        members,
    })
}

/// Everything the engine reads from `config/`.
#[derive(Clone, Debug)]
pub struct ProjectConfig {
    pub root: PathBuf,
    pub topology: Topology,
    pub defaults: BuildDefaults,
    pub abi_exclusions: Vec<AbiExclusion>,
    pub sets: Vec<UserSet>,
}

impl ProjectConfig {
    pub fn set(&self, name: &str) -> Option<&UserSet> {
        self.sets.iter().find(|s| s.name == name)
    }

    /// The `@` namespace: a name resolving to both a group and a user set is
    /// a configuration error (contract §C.2).
    pub fn validate_namespace(&self) -> Result<(), TopologyError> {
        for set in &self.sets {
            if Group::from_name(&set.name).is_some() {
                return Err(TopologyError::whole(
                    "config/sets",
                    format!(
                        "set '{}' collides with a group name — the @ namespace must be unambiguous",
                        set.name
                    ),
                ));
            }
        }
        Ok(())
    }
}

fn read_file(path: &Path) -> Result<String, TopologyError> {
    std::fs::read_to_string(path).map_err(|e| {
        TopologyError::whole(
            path.to_string_lossy().as_ref(),
            format!("cannot read configuration file: {e}"),
        )
    })
}

/// Migration diagnostics for a distributed store. An inspection with blockers
/// is provisional and must not be used by the scheduler.
pub struct TopologyInspection {
    pub topology: Topology,
    pub blockers: Vec<TopologyError>,
    pub decisions: Vec<String>,
}

pub fn inspect_distributed(root: &Path) -> Result<TopologyInspection, TopologyError> {
    let marker = root
        .join("config")
        .join(gsa_model::config::RECIPE_STORE_MARKER);
    distributed::inspect(root, &marker, &read_file(&marker)?)
}

/// Sparse stages carry one edge-free job description per selected recipe.
/// Only workers consume them. Full workspaces always resolve declarations.
pub const WORKER_MARKER: &str = "version = 1\nworkers = true\n";

pub fn worker_record(root: &Path, id: &str) -> Result<TopologyRecord, String> {
    if matches!(id, "." | "..") || RecipeId::new(id).is_err() {
        return Err(format!("invalid recipe ID '{id}'"));
    }
    let marker = root
        .join("config")
        .join(gsa_model::config::RECIPE_STORE_MARKER);
    let topology = if gsa_model::read::optional(&marker)?.as_deref() == Some(WORKER_MARKER) {
        let file = root.join("config/workers").join(id);
        let row = read_file(&file).map_err(|e| e.to_string())?;
        let parsed = parse_topology(&row, &file.to_string_lossy(), &FsProbe { root })
            .map_err(|e| e.to_string())?;
        if parsed.records.len() != 1 || !parsed.records[0].edges.is_empty() {
            return Err(format!("invalid worker description for '{id}'"));
        }
        parsed
    } else {
        load_project(root).map_err(|e| e.to_string())?.topology
    };
    topology
        .get(id)
        .cloned()
        .ok_or_else(|| format!("unknown recipe '{id}'"))
}

/// Load the whole `config/` directory with strict-loader semantics: one
/// malformed record anywhere breaks every command. `abi-exclusions.conf` and
/// `config/sets/` may be absent (empty registry / no sets); the two required
/// files must parse.
pub fn load_project(root: &Path) -> Result<ProjectConfig, TopologyError> {
    let config_dir = root.join("config");
    let marker = config_dir.join(gsa_model::config::RECIPE_STORE_MARKER);
    let marker_text = gsa_model::read::optional(&marker)
        .map_err(|reason| TopologyError::whole(&marker.to_string_lossy(), reason))?;
    let topology_text = marker_text.ok_or_else(|| {
        let legacy = config_dir.join("topology.conf");
        let message = match legacy.try_exists() {
            Ok(true) => gsa_model::config::LEGACY_HINT.to_owned(),
            Ok(false) => format!(
                "missing recipe store marker ({})",
                gsa_model::config::WORKSPACE_HINT
            ),
            Err(error) => format!("cannot inspect {}: {error}", legacy.display()),
        };
        TopologyError::whole(&marker.to_string_lossy(), message)
    })?;

    // Check store compatibility before parsing topology records.
    let defaults_path = config_dir.join("build-defaults.conf");
    let defaults = parse_build_defaults(&read_file(&defaults_path)?, "config/build-defaults.conf")?;

    let inspection = distributed::inspect(root, &marker, &topology_text)?;
    if let Some(error) = inspection.blockers.into_iter().next() {
        return Err(error);
    }
    let topology = inspection.topology;

    let exclusions_path = config_dir.join("abi-exclusions.conf");
    let abi_exclusions = match gsa_model::read::optional(&exclusions_path) {
        Ok(Some(text)) => parse_abi_exclusions(&text, "config/abi-exclusions.conf")?,
        Ok(None) => Vec::new(),
        Err(reason) => {
            return Err(TopologyError::whole(
                exclusions_path.to_string_lossy().as_ref(),
                reason,
            ));
        }
    };

    let sets_dir = config_dir.join("sets");
    let mut sets = Vec::new();
    match std::fs::symlink_metadata(&sets_dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(TopologyError::whole(
                sets_dir.to_string_lossy().as_ref(),
                format!("cannot inspect sets directory: {e}"),
            ));
        }
        Ok(_) => {
            let mut entries: Vec<PathBuf> = Vec::new();
            let dir_iter = std::fs::read_dir(&sets_dir).map_err(|e| {
                TopologyError::whole(
                    sets_dir.to_string_lossy().as_ref(),
                    format!("cannot read sets directory: {e}"),
                )
            })?;
            for entry in dir_iter {
                let entry = entry.map_err(|e| {
                    TopologyError::whole(
                        sets_dir.to_string_lossy().as_ref(),
                        format!("cannot read sets directory entry: {e}"),
                    )
                })?;
                let path = entry.path();
                let meta = std::fs::symlink_metadata(&path).map_err(|e| {
                    TopologyError::whole(
                        path.to_string_lossy().as_ref(),
                        format!("cannot inspect set entry: {e}"),
                    )
                })?;
                if meta.is_dir() {
                    continue;
                }
                entries.push(path);
            }
            entries.sort();
            for path in entries {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let file = format!("config/sets/{name}");
                sets.push(parse_set_file(&name, &read_file(&path)?, &file)?);
            }
        }
    }

    let project = ProjectConfig {
        root: root.to_path_buf(),
        topology,
        defaults,
        abi_exclusions,
        sets,
    };
    project.validate_namespace()?;
    Ok(project)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = "\
# comment
alpha|packages/git/alpha|git|
beta|packages/stable/beta|stable|alpha
gamma|packages/core/gamma|core,build-tools|alpha,beta|abi=must
delta|packages/app/delta|app|beta|app-cluster=qt5,version-sync=nvchecker
";

    #[test]
    fn valid_records_load() {
        let topo = parse_topology(VALID, "config/topology.conf", &ConstProbe(true)).unwrap();
        assert_eq!(topo.records.len(), 4);
        assert_eq!(topo.members(Group::Git).len(), 1);
        assert_eq!(topo.members(Group::BuildTools)[0].as_str(), "gamma");
        assert_eq!(topo.get("beta").unwrap().edges[0].as_str(), "alpha");
        assert_eq!(topo.get("gamma").unwrap().source_line, 4);
        // Data channel: five fields, groups in roster order.
        assert_eq!(
            topo.get("gamma").unwrap().wire(),
            "gamma|packages/core/gamma|core,build-tools|alpha,beta|abi=must"
        );
        assert_eq!(
            topo.get("alpha").unwrap().wire(),
            "alpha|packages/git/alpha|git||"
        );
    }

    #[test]
    fn validated_records_preserve_source_locations_and_reject_unknown_edges() {
        let parsed = parse_topology(VALID, "fixture", &ConstProbe(true)).unwrap();
        let mut rows = parsed.records;
        let indexed = Topology::from_validated_records(rows.clone(), "fixture").unwrap();
        assert_eq!(indexed.get("gamma").unwrap().source_line, 4);
        assert_eq!(indexed.members(Group::BuildTools)[0].as_str(), "gamma");

        rows.remove(0);
        let error = Topology::from_validated_records(rows, "fixture").unwrap_err();
        assert_eq!(error.line, Some(3));
        assert!(error
            .message
            .contains("unknown build-order edge target: alpha"));
    }

    fn reject(content: &str, needle: &str) -> TopologyError {
        let err = parse_topology(content, "config/topology.conf", &ConstProbe(true))
            .expect_err("record must be refused");
        assert!(
            err.to_string().contains(needle),
            "refusal {} must contain {needle:?}",
            err
        );
        // Every refusal names the offender and its line.
        assert!(
            err.to_string().starts_with("config/topology.conf:"),
            "refusal {} must name the file",
            err
        );
        assert!(err.line.is_some(), "refusal {} must name a line", err);
        err
    }

    #[test]
    fn malformed_records_are_refused_with_offender_and_line() {
        reject(
            "alpha|packages/git/alpha\n",
            "expected 'id|path|groups|edges[|tags]'",
        );
        reject(
            "bad id|packages/git/x|git|\n",
            "invalid topology record id 'bad id'",
        );
        reject(
            "alpha|/abs/path|git|\nalpha|packages/git/alpha|git|\n",
            "invalid topology record path for alpha",
        );
        reject(
            "alpha|packages/git/alpha|git|\nalpha|packages/git/alpha|git|\n",
            "duplicate package id in topology record: alpha",
        );
        reject("alpha|packages/git/alpha||\n", "names no group");
        reject(
            "alpha|packages/git/alpha|nope|\n",
            "unknown group in topology record alpha: nope",
        );
        reject(
            "alpha|packages/git/alpha|git,git|\n",
            "git appears twice in the groups field",
        );
        reject(
            "alpha|packages/git/alpha|git|alpha,alpha\n",
            "alpha appears twice in the edges field",
        );
        reject(
            "alpha|packages/git/alpha|git|ghost\n",
            "names an unknown build-order edge target: ghost",
        );
        reject(
            "alpha|packages/git/alpha|git||abi=maybe\n",
            "unknown tag in topology record alpha: abi=maybe",
        );
        reject(
            "alpha|packages/git/alpha|git||abi=must,abi=should\n",
            "names both abi=must and abi=should",
        );
        reject(
            "alpha|packages/git/alpha|git||app-cluster=a,app-cluster=b\n",
            "names more than one app-cluster tag",
        );
        let err = reject(
            "ok|packages/git/ok|git|\nok|packages/git/ok|git|\n",
            "duplicate package id in topology record: ok",
        );
        assert_eq!(err.line, Some(2));
    }

    #[test]
    fn missing_pkgbuild_is_refused() {
        let err = parse_topology(
            "alpha|packages/git/alpha|git|\n",
            "config/topology.conf",
            &ConstProbe(false),
        )
        .unwrap_err();
        assert!(err
            .to_string()
            .contains("invalid topology record path for alpha"));
    }

    #[test]
    fn build_defaults_parse_and_validate() {
        let default = parse_build_defaults("", "config/build-defaults.conf").unwrap();
        assert_eq!(default.intensity, "medium");
        let retired =
            parse_build_defaults("intensity=max", "config/build-defaults.conf").unwrap_err();
        assert!(retired.to_string().contains("low, medium, high, xhigh"));
        let ok = parse_build_defaults(
            "lanes=auto\njobs=4\nintensity=xhigh\nmemory_per_job_gib=3\n",
            "config/build-defaults.conf",
        )
        .unwrap();
        assert_eq!(ok.lanes, "auto");
        assert_eq!(ok.jobs, "4");
        // Whitespace around `=` is the shape gsa.conf accepts (and every
        // INI reader writes); calling a correctly spelled key "unknown" sent
        // the reader after a non-existent problem (blind review, 2026-11-11).
        let spaced = parse_build_defaults(
            "lanes = 1\njobs = 2\nintensity = low\n",
            "config/build-defaults.conf",
        )
        .unwrap();
        assert_eq!(spaced.lanes, "1");
        assert_eq!(spaced.jobs, "2");
        assert_eq!(spaced.intensity, "low");
        // `state_dir` retired (2026-10-28): it was a silent no-op — the §J.3
        // ladder lives in gsa.conf, and the key names that home instead of
        // hiding a dead knob.
        let err =
            parse_build_defaults("state_dir=auto\n", "config/build-defaults.conf").unwrap_err();
        assert!(err.to_string().contains("gsa.conf"));
        assert!(err.to_string().contains("state_dir is not a build default"));
        let err = parse_build_defaults("bogus=1\n", "config/build-defaults.conf").unwrap_err();
        assert!(err.to_string().contains("config/build-defaults.conf:1"));
        assert!(err.to_string().contains("unknown key"));
        let err = parse_build_defaults("lanes\n", "config/build-defaults.conf").unwrap_err();
        assert!(err.to_string().contains("expected 'key=value'"));
        let err = parse_build_defaults("intensity=ludicrous\n", "config/build-defaults.conf")
            .unwrap_err();
        assert!(err.to_string().contains("invalid value for intensity"));
    }

    #[test]
    fn store_format_absent_is_the_legacy_format() {
        let defaults = parse_build_defaults("lanes=auto\n", "config/build-defaults.conf").unwrap();
        assert_eq!(defaults.store_format, "1");
    }

    #[test]
    fn store_format_default_agrees_with_the_supported_maximum() {
        // A bump of one side without the other must fail the suite: moving
        // STORE_FORMAT_MAX re-opens the question of what an absent key means,
        // and moving the default without teaching the parser the new format
        // would let a store be read by an engine that does not know it.
        assert_eq!(
            BuildDefaults::default().store_format,
            STORE_FORMAT_MAX.to_string()
        );
    }

    #[test]
    fn store_format_one_is_accepted() {
        let defaults =
            parse_build_defaults("store_format=1\n", "config/build-defaults.conf").unwrap();
        assert_eq!(defaults.store_format, "1");
    }

    #[test]
    fn store_format_two_is_refused_by_the_compatibility_gate() {
        let err =
            parse_build_defaults("store_format=2\n", "config/build-defaults.conf").unwrap_err();
        assert_eq!(
            err.message,
            "recipe store format 2 needs a newer gsa (this build supports 1) — run 'sudo pacman -Syu gsa-pm'"
        );
        // Named like every other build-defaults refusal: file and line.
        assert_eq!(err.file, "config/build-defaults.conf");
        assert_eq!(err.line, Some(1));
    }

    #[test]
    fn store_format_above_the_maximum_is_refused_whatever_the_number() {
        let err = parse_build_defaults("store_format=4294967295\n", "config/build-defaults.conf")
            .unwrap_err();
        assert!(err.message.contains("needs a newer gsa"));
        assert!(err.message.contains("recipe store format 4294967295"));
        // Beyond u32 is a bad value, not a newer store.
        let err = parse_build_defaults("store_format=4294967296\n", "config/build-defaults.conf")
            .unwrap_err();
        assert!(err.message.contains("invalid value for store_format"));
    }

    #[test]
    fn store_format_non_numeric_names_its_file_and_line() {
        let err = parse_build_defaults(
            "lanes=auto\nstore_format=abc\n",
            "config/build-defaults.conf",
        )
        .unwrap_err();
        assert_eq!(err.file, "config/build-defaults.conf");
        assert_eq!(err.line, Some(2));
        assert!(
            err.message
                .contains("invalid value for store_format (expected a non-negative integer): abc"),
            "message was: {}",
            err.message
        );
    }

    #[test]
    fn abi_exclusions_parse_and_validate() {
        let rows = parse_abi_exclusions(
            "# seed\nlinux-headers|kernel header payload|2027-04-01\n",
            "config/abi-exclusions.conf",
        )
        .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "linux-headers");
        assert!(parse_abi_exclusions("a|b|\n", "f")
            .unwrap_err()
            .to_string()
            .contains("no ISO review-by date"));
        assert!(parse_abi_exclusions("a||2027-04-01\n", "f")
            .unwrap_err()
            .to_string()
            .contains("has no reason"));
        assert!(
            parse_abi_exclusions("a|b|2027-04-01\na|b|2027-04-01\n", "f")
                .unwrap_err()
                .to_string()
                .contains("duplicate abi-exclusions id: a")
        );
    }

    #[test]
    fn set_files_parse_and_namespaces_stay_unambiguous() {
        let set = parse_set_file("mine", "# pick\nalpha\nbeta\n", "config/sets/mine").unwrap();
        assert_eq!(set.members, vec!["alpha", "beta"]);
        let mut topo = Topology::default();
        topo.records.push(TopologyRecord {
            id: RecipeId::new("alpha").unwrap(),
            path: "packages/git/alpha".to_string(),
            groups: vec![Group::Git],
            edges: vec![],
            tags: vec![],
            source_line: 1,
        });
        let project = ProjectConfig {
            root: PathBuf::from("."),
            topology: topo,
            defaults: BuildDefaults::default(),
            abi_exclusions: vec![],
            sets: vec![UserSet {
                name: "git".to_string(),
                members: vec![],
            }],
        };
        assert!(project
            .validate_namespace()
            .unwrap_err()
            .to_string()
            .contains("collides with a group name"));
    }

    #[test]
    fn missing_workspace_reports_topology_discovery_before_defaults() {
        let dir = std::env::temp_dir().join(format!("gsa-topo-absent-{}", std::process::id()));
        let err = load_project(&dir).unwrap_err();
        assert!(err.file.ends_with("config/recipe-store.toml"));
        assert!(err.message.contains(gsa_model::config::WORKSPACE_HINT));
    }

    #[test]
    fn broken_exclusions_or_sets_fail_instead_of_silently_absent() {
        let dir = std::env::temp_dir().join(format!("gsa-topo-broken-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("config/sets")).unwrap();
        std::fs::create_dir_all(dir.join("packages/a")).unwrap();
        std::fs::write(dir.join("packages/a/PKGBUILD"), "pkgname=a\n").unwrap();
        std::fs::write(dir.join("config/build-defaults.conf"), "store_format = 1\n").unwrap();
        std::fs::write(dir.join("config/recipe-store.toml"), "version = 1\n").unwrap();
        std::fs::write(
            dir.join("packages/a/gsa.toml"),
            "id = \"a\"\ngroups = [\"core\"]\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("packages/a/.SRCINFO"),
            "pkgbase = a\npkgver = 1\npkgrel = 1\npkgname = a\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(dir.join("missing"), dir.join("config/abi-exclusions.conf"))
            .unwrap();

        let err = load_project(&dir).unwrap_err();
        assert!(
            err.to_string().contains("abi-exclusions") || err.to_string().contains("cannot read"),
            "{err}"
        );

        std::fs::remove_file(dir.join("config/abi-exclusions.conf")).unwrap();
        std::os::unix::fs::symlink(dir.join("missing"), dir.join("config/sets/broken")).unwrap();
        let err = load_project(&dir).unwrap_err();
        assert!(
            err.to_string().contains("sets") || err.to_string().contains("cannot read"),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn arbitrary_bytes_never_panic() {
        // Deterministic xorshift fuzz: every parser must answer with a
        // structured result, never a panic.
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        for _ in 0..2000 {
            let mut next = || {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state
            };
            let len = (next() % 96) as usize;
            let bytes: Vec<u8> = (0..len).map(|_| (next() & 0xff) as u8).collect();
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let _ = parse_topology(&text, "fuzz", &ConstProbe(true));
            let _ = parse_build_defaults(&text, "fuzz");
            let _ = parse_abi_exclusions(&text, "fuzz");
            let _ = parse_set_file("set", &text, "fuzz");
        }
    }
}
