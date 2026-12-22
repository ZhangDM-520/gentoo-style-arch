//! Installed provenance and a snapshot of required runtime dependencies.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use gsa_recipe::dependency::{atom, satisfies, CmpOp};
use serde::{Deserialize, Serialize};

use crate::{localdb::EntryIdentity, LocalDb};

#[derive(Default, Deserialize, Serialize)]
#[serde(transparent)]
struct Graph {
    packages: BTreeMap<String, Requirements>,
}

type Requirements = BTreeMap<String, BTreeSet<String>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum OwnerStatus {
    Current,
    Replaced,
    Missing,
    Unknown,
}

impl std::fmt::Display for OwnerStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Current => "current",
            Self::Replaced => "replaced",
            Self::Missing => "missing",
            Self::Unknown => "unknown",
        })
    }
}

#[derive(Deserialize, Serialize)]
struct Database {
    format: u32,
    targets: BTreeMap<PathBuf, Snapshot>,
}

#[derive(Default, Deserialize, Serialize)]
struct Snapshot {
    owners: BTreeMap<String, Owner>,
    graph: Graph,
}

/// The upstream packaging revision used by an external build.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RecipeOrigin {
    pub source: String,
    pub base: String,
    pub commit: String,
    pub dependencies: BTreeMap<String, String>,
}

#[derive(Deserialize, Serialize)]
struct Owner {
    version: String,
    recipe: Option<String>,
    archive_sha256: String,
    run_id: String,
    identity: EntryIdentity,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    vcs_revisions: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    snapshot_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin: Option<RecipeOrigin>,
}

#[derive(Clone, Debug)]
pub struct Incoming {
    previous: Option<EntryIdentity>,
    name: String,
    version: String,
    recipe: Option<String>,
    archive_sha256: String,
    vcs_revisions: BTreeMap<String, String>,
    snapshot_commit: Option<String>,
    origin: Option<RecipeOrigin>,
}

impl Incoming {
    fn capture(db: &LocalDb, archive: &Path, recipe: Option<String>) -> Result<Self, String> {
        let info = gsa_recipe::pkginfo::read_pkginfo(archive).map_err(|error| error.to_string())?;
        let (archive_sha256, archive_size) =
            gsa_state::index::hash_archive(archive).map_err(|error| error.to_string())?;
        let vcs_revisions = read_vcs_revisions(archive, &archive_sha256, archive_size);
        Ok(Self {
            previous: db.entry_identity(&info.pkgname),
            name: info.pkgname,
            version: info.version,
            recipe,
            archive_sha256,
            vcs_revisions,
            snapshot_commit: None,
            origin: None,
        })
    }
}

fn read_vcs_revisions(archive: &Path, digest: &str, size: u64) -> BTreeMap<String, String> {
    use gsa_recipe::freshness::{manifest_path, VcsBaseline};
    use std::io::Read;
    let baseline = (|| {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(manifest_path(archive))
            .ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        let mut text = String::new();
        const LIMIT: u64 = 1024 * 1024;
        let length = file.take(LIMIT + 1).read_to_string(&mut text).ok()?;
        if length as u64 > LIMIT {
            return None;
        }
        let baseline = VcsBaseline::parse(&text).ok()?;
        (baseline.archive_sha256 == digest && baseline.archive_size == size).then_some(baseline)
    })();
    baseline
        .into_iter()
        .flat_map(|baseline| baseline.rows)
        .map(|row| (row.key, row.revision))
        .collect()
}

pub(crate) fn attach_snapshot_commit(incoming: &mut [Incoming], recipe_dir: &Path) {
    use gsa_recipe::freshness::{source_vcs, vcs_source_key, vcs_source_ref_info, RefKind};
    if !incoming.iter().any(|item| !item.vcs_revisions.is_empty()) {
        return;
    }
    let Ok(sources) = gsa_recipe::sync::pkgbuild_array_checked(recipe_dir, "source") else {
        return;
    };
    let Some(primary) = sources.iter().find(|entry| source_vcs(entry).is_some()) else {
        return;
    };
    let Some(source) = vcs_source_ref_info(primary).filter(|source| source.kind == RefKind::Commit)
    else {
        return;
    };
    let key = vcs_source_key(primary);
    for item in incoming {
        if let Some(revision) = item.vcs_revisions.get(&key) {
            if revision
                .to_ascii_lowercase()
                .starts_with(&source.value.to_ascii_lowercase())
            {
                item.snapshot_commit = Some(revision.clone());
            }
        }
    }
}

pub struct CurrentOwner {
    pub name: String,
    pub recipe: String,
    pub version: String,
    pub vcs_revisions: BTreeMap<String, String>,
    pub snapshot_commit: Option<String>,
    pub origin: Option<RecipeOrigin>,
}

/// Read ownership against the live pacman database after the stock transaction.
pub fn current(state: &Path, root: &Path) -> Result<Vec<CurrentOwner>, String> {
    let (snapshot, installed) = live_snapshot(state, root)?;
    reconcile_owners(&snapshot, &installed)
}

/// Explicit archive installs can be protected without being update candidates.
pub fn current_output_names(state: &Path, root: &Path) -> Result<Vec<String>, String> {
    let (snapshot, installed) = live_snapshot(state, root)?;
    Ok(current_owners(&installed, &snapshot)?
        .into_iter()
        .filter_map(|(name, status)| (status == OwnerStatus::Current).then_some(name))
        .collect())
}

fn live_snapshot(state: &Path, root: &Path) -> Result<(Snapshot, LocalDb), String> {
    let (mut snapshot, receipts) = read_ownership(state, root)?;
    let installed = complete_db(root, !snapshot.owners.is_empty() || receipts.is_some())?;
    if let Some(receipts) = receipts {
        replay_receipts(&installed, &mut snapshot, receipts)?;
    }
    Ok((snapshot, installed))
}

/// Reconcile ownership against the caller's installed package view.
pub fn current_from_db(
    state: &Path,
    root: &Path,
    installed: &LocalDb,
) -> Result<Vec<CurrentOwner>, String> {
    let (mut snapshot, receipts) = read_ownership(state, root)?;
    if let Some(receipts) = receipts {
        replay_receipts(installed, &mut snapshot, receipts)?;
    }
    reconcile_owners(&snapshot, installed)
}

fn read_ownership(state: &Path, root: &Path) -> Result<(Snapshot, Option<Snapshot>), String> {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    // A writer saves the snapshot before it clears receipts. Read in reverse
    // order so a reader racing that clear still sees the confirmed owner.
    let mut receipts = Database::load(&state.join("ownership-receipts.json"))?;
    let mut database = Database::load(&state.join("ownership.json"))?;
    Ok((
        database.targets.remove(&root).unwrap_or_default(),
        receipts.targets.remove(&root),
    ))
}

fn reconcile_owners(snapshot: &Snapshot, installed: &LocalDb) -> Result<Vec<CurrentOwner>, String> {
    let mut owners = Vec::new();
    for (name, owner) in &snapshot.owners {
        if let Some(recipe) = &owner.recipe {
            if owner_status(installed, name, owner)? == OwnerStatus::Current {
                owners.push(CurrentOwner {
                    name: name.clone(),
                    version: owner.version.clone(),
                    recipe: recipe.clone(),
                    vcs_revisions: owner.vcs_revisions.clone(),
                    snapshot_commit: owner.snapshot_commit.clone(),
                    origin: owner.origin.clone(),
                });
            }
        }
    }
    Ok(owners)
}

impl Database {
    fn load(path: &Path) -> Result<Self, String> {
        let result = (|| {
            let mut options = OpenOptions::new();
            options
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            let file = match options.open(path) {
                Ok(file) => file,
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    return Ok(Self {
                        format: 1,
                        targets: BTreeMap::new(),
                    });
                }
                Err(error) => return Err(error.to_string()),
            };
            let meta = file.metadata().map_err(|error| error.to_string())?;
            if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
                return Err(
                    "expected a regular root-owned file without group or other write access".into(),
                );
            }
            let database: Self =
                serde_json::from_reader(file).map_err(|error| error.to_string())?;
            if database.format != 1 {
                return Err(format!("unsupported ownership format {}", database.format));
            }
            Ok(database)
        })();
        result.map_err(|error| format!("{}: {error}", path.display()))
    }

    fn save(&self, path: &Path) -> Result<(), String> {
        let parent = path
            .parent()
            .ok_or("ownership database has no parent directory")?;
        let metadata = fs::symlink_metadata(parent).map_err(|error| error.to_string())?;
        if !metadata.is_dir() || metadata.uid() != 0 || metadata.mode() & 0o022 != 0 {
            return Err(format!(
                "{} must be a root-owned state directory without group or other write access",
                parent.display()
            ));
        }

        let temp = path.with_extension(format!("tmp.{}", std::process::id()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(&temp)
            .map_err(|error| format!("{}: {error}", temp.display()))?;
        let result = (|| -> Result<(), String> {
            serde_json::to_writer(&mut file, self).map_err(|error| error.to_string())?;
            file.write_all(b"\n").map_err(|error| error.to_string())?;
            file.sync_all().map_err(|error| error.to_string())?;
            fs::rename(&temp, path).map_err(|error| error.to_string())?;
            fs::File::open(parent)
                .and_then(|directory| directory.sync_all())
                .map_err(|error| error.to_string())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result.map_err(|error| format!("{}: {error}", path.display()))
    }
}

fn owner_status(db: &LocalDb, name: &str, owner: &Owner) -> Result<OwnerStatus, String> {
    let Some(pkg) = db.get(name) else {
        return Ok(OwnerStatus::Missing);
    };
    let identity = db
        .entry_identity(name)
        .ok_or_else(|| format!("cannot verify installed entry for {name}"))?;
    Ok(
        if pkg.version == owner.version && identity == owner.identity {
            OwnerStatus::Current
        } else {
            OwnerStatus::Replaced
        },
    )
}

fn complete_db(root: &Path, require_local: bool) -> Result<LocalDb, String> {
    if require_local {
        fs::metadata(root.join("local"))
            .map_err(|error| format!("cannot read pacman local database: {error}"))?;
    }
    let db = LocalDb::load(root)?;
    ensure_complete(&db)?;
    Ok(db)
}

fn ensure_complete(db: &LocalDb) -> Result<(), String> {
    if let Some(entry) = db.unreadable.first() {
        return Err(format!("incomplete pacman database: {entry}"));
    }
    Ok(())
}

fn runtime_graph(db: &LocalDb, roots: impl Iterator<Item = String>) -> Result<Graph, String> {
    let mut pending: Vec<_> = roots.collect();
    if pending.is_empty() {
        return Ok(Graph::default());
    }
    let mut providers: BTreeMap<&str, Vec<(&str, Option<&str>)>> = BTreeMap::new();
    for pkg in db.packages() {
        providers
            .entry(&pkg.name)
            .or_default()
            .push((&pkg.name, Some(&pkg.version)));
        for provide in &pkg.provides {
            let provide = atom(provide)
                .ok_or_else(|| format!("invalid provide {provide} from {}", pkg.name))?;
            let version = match provide.constraint {
                None => None,
                Some((CmpOp::Eq, version)) => Some(version),
                _ => {
                    return Err(format!(
                        "invalid provide constraint for {} from {}",
                        provide.name, pkg.name
                    ))
                }
            };
            providers
                .entry(provide.name)
                .or_default()
                .push((&pkg.name, version));
        }
    }

    let mut comparisons = BTreeMap::new();
    let mut graph = Graph::default();
    while let Some(name) = pending.pop() {
        if graph.packages.contains_key(&name) {
            continue;
        }
        let pkg = db
            .get(&name)
            .ok_or_else(|| format!("missing graph node {name}"))?;
        let mut edges = BTreeMap::new();
        for dependency in &pkg.depends {
            let atom = atom(dependency)
                .ok_or_else(|| format!("invalid dependency {dependency} from {name}"))?;
            let mut matches = BTreeSet::new();
            for &(provider, version) in providers.get(atom.name).into_iter().flatten() {
                if satisfies(
                    version.unwrap_or_default(),
                    atom.constraint,
                    &mut comparisons,
                )
                .ok_or_else(|| {
                    format!("cannot compare versions for {dependency} (vercmp failed)")
                })? {
                    matches.insert(provider.to_owned());
                }
            }
            pending.extend(matches.iter().cloned());
            edges.insert(dependency.clone(), matches);
        }
        graph.packages.insert(name, edges);
    }
    Ok(graph)
}

fn current_owners(db: &LocalDb, snapshot: &Snapshot) -> Result<Vec<(String, OwnerStatus)>, String> {
    snapshot
        .owners
        .iter()
        .map(|(name, owner)| Ok((name.clone(), owner_status(db, name, owner)?)))
        .collect()
}

/// Caller holds the engine run lock for writes.
pub fn refresh(state: &Path, root: &Path, apply: bool) -> Result<Vec<String>, String> {
    refresh_with_db(state, root, apply, None)
}

fn refresh_with_db(
    state: &Path,
    root: &Path,
    apply: bool,
    settled: Option<&LocalDb>,
) -> Result<Vec<String>, String> {
    let root = root
        .canonicalize()
        .map_err(|error| format!("{}: {error}", root.display()))?;
    let path = state.join("ownership.json");
    let mut database = Database::load(&path)?;
    let receipt_path = state.join("ownership-receipts.json");
    let mut receipts = Database::load(&receipt_path)?;
    let replay = receipts.targets.remove(&root);
    let snapshot = database.targets.entry(root.clone()).or_default();
    let require_local = !snapshot.owners.is_empty() || replay.is_some();
    let loaded;
    let db = if let Some(db) = settled {
        if require_local {
            fs::metadata(root.join("local"))
                .map_err(|error| format!("cannot read pacman local database: {error}"))?;
        }
        ensure_complete(db)?;
        db
    } else {
        loaded = complete_db(&root, require_local)?;
        &loaded
    };
    let mut rows = Vec::new();
    for (name, status) in current_owners(db, snapshot)? {
        if status != OwnerStatus::Current {
            snapshot.owners.remove(&name);
            rows.push(format!("retire {name} {status}"));
        }
    }
    let had_receipts = replay.is_some();
    if let Some(replay) = replay {
        rows.extend(replay_receipts(db, snapshot, replay)?);
    }

    let graph = runtime_graph(db, snapshot.owners.keys().cloned())?;
    rows.extend(graph_changes(&snapshot.graph, &graph));
    snapshot.graph = graph;
    if apply {
        if !rows.is_empty() {
            Database::save(&database, &path)?;
        }
        if had_receipts {
            receipts.save(&receipt_path)?;
        }
    }
    Ok(rows)
}

fn replay_receipts(
    db: &LocalDb,
    snapshot: &mut Snapshot,
    replay: Snapshot,
) -> Result<Vec<String>, String> {
    let mut rows = Vec::new();
    for (name, owner) in replay.owners {
        let status = owner_status(db, &name, &owner)?;
        if status != OwnerStatus::Current {
            rows.push(format!("discard receipt {name} {status}"));
        } else if !snapshot.owners.get(&name).is_some_and(|stored| {
            stored.identity == owner.identity
                && stored.archive_sha256 == owner.archive_sha256
                && stored.run_id == owner.run_id
        }) {
            rows.push(format!("record {name} {}", owner.version));
            snapshot.owners.insert(name, owner);
        }
    }
    Ok(rows)
}

fn graph_changes(old: &Graph, new: &Graph) -> Vec<String> {
    let mut rows = Vec::new();
    for (label, from, against) in [("removed", old, new), ("added", new, old)] {
        for (name, edges) in &from.packages {
            for (requirement, providers) in edges {
                let other = against
                    .packages
                    .get(name)
                    .and_then(|edges| edges.get(requirement));
                if providers.is_empty() && other.is_none_or(|other| !other.is_empty()) {
                    rows.push(format!("{label} {name} {requirement} unresolved"));
                }
                for provider in providers
                    .iter()
                    .filter(|provider| other.is_none_or(|set| !set.contains(*provider)))
                {
                    rows.push(format!("{label} {name} {requirement} {provider}"));
                }
            }
        }
    }
    rows
}

fn chain(graph: &Graph, target: &str) -> Graph {
    let mut seen = Graph::default();
    let mut pending = vec![target];
    while let Some(name) = pending.pop() {
        if seen.packages.contains_key(name) {
            continue;
        }
        if let Some(edges) = graph.packages.get(name) {
            pending.extend(edges.values().flatten().map(String::as_str));
            seen.packages.insert(name.to_string(), edges.clone());
        }
    }
    seen
}

fn chain_rows(rows: &mut Vec<String>, label: &str, graph: &Graph, target: &str, selected: &Graph) {
    for (name, edges) in &selected.packages {
        for (requirement, providers) in edges {
            if providers.is_empty() {
                rows.push(format!("{label} depends {name} {requirement} unresolved"));
            } else {
                for provider in providers {
                    rows.push(format!("{label} depends {name} {requirement} {provider}"));
                }
            }
        }
    }
    for (name, edges) in &graph.packages {
        for (requirement, providers) in edges {
            if providers.contains(target) {
                rows.push(format!("{label} required-by {target} {name} {requirement}"));
            }
        }
    }
}

pub fn report(state: &Path, root: &Path, targets: &[String]) -> Result<Vec<String>, String> {
    let (mut snapshot, receipts) = read_ownership(state, root)?;
    let live = (|| {
        let db = complete_db(root, !snapshot.owners.is_empty() || receipts.is_some())?;
        if let Some(receipts) = receipts {
            replay_receipts(&db, &mut snapshot, receipts)?;
        }
        let statuses: BTreeMap<_, _> = current_owners(&db, &snapshot)?.into_iter().collect();
        let graph = runtime_graph(
            &db,
            statuses
                .iter()
                .filter(|(_, status)| **status == OwnerStatus::Current)
                .map(|(name, _)| name.clone()),
        );
        Ok::<_, String>((statuses, graph))
    })();
    let mut rows = Vec::new();
    match &live {
        Err(error) | Ok((_, Err(error))) => rows.push(format!("live unknown {error}")),
        _ => {}
    }
    for (name, owner) in &snapshot.owners {
        if targets.is_empty() || targets.contains(name) {
            let status = live
                .as_ref()
                .ok()
                .and_then(|(statuses, _)| statuses.get(name))
                .copied()
                .unwrap_or(OwnerStatus::Unknown);
            rows.push(format!(
                "owner {name} {} {status} recipe={} run={} sha256={}",
                owner.version,
                owner.recipe.as_deref().unwrap_or("-"),
                owner.run_id,
                owner.archive_sha256
            ));
            if let Some(origin) = &owner.origin {
                rows.push(format!(
                    "origin {name} {} {} {}",
                    origin.source, origin.base, origin.commit
                ));
                for (requirement, provider) in &origin.dependencies {
                    rows.push(format!("build-dependency {name} {requirement} {provider}"));
                }
            }
        }
    }
    for target in targets {
        if !snapshot.owners.contains_key(target) {
            rows.push(format!("untracked {target}"));
        }
        let stored = chain(&snapshot.graph, target);
        chain_rows(&mut rows, "stored", &snapshot.graph, target, &stored);
        if let Ok((_, Ok(graph))) = &live {
            let current = chain(graph, target);
            chain_rows(&mut rows, "live", graph, target, &current);
            rows.extend(graph_changes(&stored, &current));
        }
    }
    if rows.is_empty() {
        rows.push("empty no tracked installations".into());
    }
    Ok(rows)
}

/// Persist only confirmed transaction results, bound to the landed local DB identity.
fn save_receipts(
    state: &Path,
    root: &Path,
    incoming: Vec<Incoming>,
    run_id: &str,
    db: &LocalDb,
) -> Result<(), String> {
    if incoming.is_empty() {
        return Ok(());
    }
    let root = root
        .canonicalize()
        .map_err(|error| format!("{}: {error}", root.display()))?;
    let path = state.join("ownership-receipts.json");
    let mut receipts = Database::load(&path)?;
    let pending = receipts.targets.entry(root.clone()).or_default();
    let mut failures = Vec::new();
    for item in incoming {
        let Some(identity) = db.entry_identity(&item.name).filter(|_| {
            db.get(&item.name)
                .is_some_and(|pkg| pkg.version == item.version)
        }) else {
            failures.push(format!(
                "cannot verify installed {} {}",
                item.name, item.version
            ));
            continue;
        };
        if item.previous == Some(identity) {
            continue;
        }
        pending.owners.insert(
            item.name,
            Owner {
                version: item.version,
                recipe: item.recipe,
                archive_sha256: item.archive_sha256,
                vcs_revisions: item.vcs_revisions,
                snapshot_commit: item.snapshot_commit,
                origin: item.origin,
                run_id: run_id.into(),
                identity,
            },
        );
    }
    receipts.save(&path)?;
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

/// Report a bookkeeping error without changing the outcome of the transaction.
pub(crate) fn record_landed(
    state: &Path,
    root: &Path,
    incoming: Result<Vec<Incoming>, String>,
    run_id: &str,
    err: &mut dyn Write,
) -> Option<LocalDb> {
    let mut settled = None;
    let result = incoming.and_then(|incoming| {
        let db = LocalDb::load_paths(root)?;
        let db = settled.insert(db);
        save_receipts(state, root, incoming, run_id, db)?;
        refresh_with_db(state, root, true, Some(db))
    });
    if let Err(error) = result {
        let _ = writeln!(
            err,
            "gsa: install landed; ownership bookkeeping incomplete: {error}"
        );
    }
    settled
}

pub(crate) fn attach_origin(incoming: &mut [Incoming], origin: Option<&RecipeOrigin>) {
    for item in incoming {
        item.origin = origin.cloned();
    }
}

pub fn capture(
    root: &Path,
    archives: impl Iterator<Item = (impl AsRef<Path>, Option<String>)>,
) -> Result<Vec<Incoming>, String> {
    let mut archives = archives.peekable();
    if archives.peek().is_none() {
        return Ok(Vec::new());
    }
    let db = complete_db(root, false)?;
    archives
        .map(|(archive, recipe)| Incoming::capture(&db, archive.as_ref(), recipe))
        .collect()
}
