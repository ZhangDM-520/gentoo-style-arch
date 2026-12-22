//! Remote catalog decoding and the unprivileged completion cache.

use crate::output::{legacy, Line};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

mod archive;
mod completion;
mod publication;

pub(crate) use completion::{for_completion, refresh_completion};

use gsa_model::RecipeId;
use gsa_topo::UpdateMode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// An explicit catalog takes precedence over a development workspace.
pub(crate) fn manifest_url() -> Result<Option<String>, String> {
    let cfg = gsa_model::config::load()?;
    if cfg.recipe_manifest_url.is_some() {
        return Ok(cfg.recipe_manifest_url);
    }
    if cfg.project.is_some() || crate::cwd_workspace().is_some() {
        return Ok(None);
    }
    Ok(Some(
        gsa_model::config::DEFAULT_RECIPE_MANIFEST_URL.to_owned(),
    ))
}

const LIMIT: u64 = 16 * 1024 * 1024;
const TTL: Duration = Duration::from_secs(3600);

#[derive(Deserialize)]
pub(crate) struct Catalog {
    format: u32,
    #[serde(skip)]
    pub digest: String,
    #[serde(skip)]
    origin: Option<String>,
    pub recipes: Vec<Entry>,
    shared: BTreeMap<String, String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Entry {
    #[serde(flatten)]
    pub metadata: gsa_topo::CatalogRecipe,
    bundle: Bundle,
    source_tree: Option<String>,
    #[serde(default)]
    source_links: BTreeMap<String, String>,
    pub update_mode: UpdateMode,
    pub stock: BTreeMap<String, String>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Bundle {
    url: String,
    sha256: String,
}

fn https(value: &str) -> bool {
    value.strip_prefix("https://").is_some_and(|rest| {
        !rest.starts_with('/') && !rest.is_empty() && !rest.contains(char::is_whitespace)
    })
}

fn decode(data: &[u8]) -> Option<Catalog> {
    let mut catalog: Catalog = serde_json::from_slice(data).ok()?;
    let mut ids = BTreeSet::new();
    if catalog.format != 1
        || catalog.recipes.is_empty()
        || catalog.recipes.iter().any(|entry| {
            let metadata = &entry.metadata;
            !valid_id(&metadata.id)
                || !ids.insert(&metadata.id)
                || metadata.path != format!("packages/{}", metadata.id)
                || metadata.groups.is_empty()
                || metadata.groups.iter().any(|group| {
                    !matches!(
                        group.as_str(),
                        "git" | "stable" | "core" | "misc" | "app" | "build-tools"
                    )
                })
                || metadata.srcinfo.outputs.is_empty()
                || metadata.srcinfo.outputs.keys().any(|id| !valid_id(id))
                || entry.stock.iter().any(|(output, stock)| {
                    !matches!(entry.update_mode, UpdateMode::Stable)
                        || !metadata.srcinfo.outputs.contains_key(output)
                        || !valid_id(stock)
                })
                || !valid_bundle(&entry.bundle)
        })
    {
        return None;
    }
    catalog.digest = format!("{:x}", Sha256::digest(data));
    Some(catalog)
}

pub(crate) fn valid_id(id: &str) -> bool {
    !matches!(id, "." | "..") && RecipeId::new(id).is_ok()
}

pub(crate) fn cache_base() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            gsa_model::config::build_user_home()
                .ok()
                .map(|home| home.join(".cache"))
        })?;
    Some(base.join("gsa"))
}

fn cache_path(url: &str) -> Option<PathBuf> {
    let key = format!("{:x}", Sha256::digest(url.as_bytes()));
    Some(cache_base()?.join("catalogs").join(format!("{key}.json")))
}

fn read_cache(path: &Path) -> Option<(Vec<u8>, bool)> {
    let (bytes, metadata) = read_regular(path, LIMIT)?;
    let fresh = metadata
        .modified()
        .ok()
        .is_some_and(|mtime| mtime.elapsed().is_ok_and(|age| age < TTL));
    Some((bytes, fresh))
}

fn limited(reader: impl Read) -> Option<Vec<u8>> {
    bounded(reader, LIMIT)
}

pub(crate) fn bounded(reader: impl Read, limit: u64) -> Option<Vec<u8>> {
    read_limited(reader, limit).ok()
}

#[derive(Debug)]
enum FetchError {
    Spawn,
    Http,
    Timeout,
    TooLarge,
    Transport,
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Spawn => "cannot start curl",
            Self::Http => "HTTP error",
            Self::Timeout => "download timed out",
            Self::TooLarge => "download exceeds size limit",
            Self::Transport => "transport failure",
        })
    }
}

fn read_limited(reader: impl Read, limit: u64) -> Result<Vec<u8>, FetchError> {
    let mut bytes = Vec::new();
    reader
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| FetchError::Transport)?;
    if bytes.len() as u64 > limit {
        return Err(FetchError::TooLarge);
    }
    Ok(bytes)
}

fn fetch_manifest(url: &str, seconds: &str) -> Result<Vec<u8>, FetchError> {
    fetch(
        url,
        seconds,
        LIMIT,
        &["--header", "Cache-Control: no-cache"],
    )
}

fn fetch(url: &str, seconds: &str, limit: u64, options: &[&str]) -> Result<Vec<u8>, FetchError> {
    let size = limit.to_string();
    let mut child = Command::new("curl")
        .args([
            "--disable",
            "--globoff",
            "--silent",
            "--fail",
            "--location",
            "--max-redirs",
            "3",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-time",
            seconds,
            "--max-filesize",
            &size,
        ])
        .args(options)
        .args(["--", url])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| FetchError::Spawn)?;
    let bytes = read_limited(child.stdout.take().expect("piped curl output"), limit);
    let status = child.wait().map_err(|_| FetchError::Transport)?;
    let bytes = bytes?;
    match status.code() {
        Some(0) => Ok(bytes),
        Some(22) => Err(FetchError::Http),
        Some(28) => Err(FetchError::Timeout),
        Some(63) => Err(FetchError::TooLarge),
        _ => Err(FetchError::Transport),
    }
}

pub(crate) fn save(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    fs::create_dir_all(path.parent().expect("catalog cache path has a parent"))?;
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let temp = path.with_extension(format!("{}.{}.tmp", std::process::id(), nonce.as_nanos()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = file.write_all(bytes).and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

pub(crate) fn for_report(url: &str, err: &mut dyn Write) -> Option<Catalog> {
    let (catalog, fresh) = advisory(url)?;
    if !fresh {
        let message = if gsa_model::privilege::effective_uid() == 0 {
            "using stale cached recipe catalog"
        } else {
            "refresh failed, using stale recipe catalog"
        };
        let _ = writeln!(err, "{}", legacy(Line::Warning, "warning: ", message));
    }
    Some(catalog)
}

fn advisory(url: &str) -> Option<(Catalog, bool)> {
    // Never write to a user cache from a privileged process.
    if !https(url) {
        return None;
    }
    if gsa_model::privilege::effective_uid() == 0 {
        return cached_for_report(url);
    }
    let path = cache_path(url)?;
    let cached = cached_for_report(url);
    if matches!(cached, Some((_, true))) {
        return cached;
    }
    if let Ok(bytes) = fetch_manifest(url, "1") {
        if let Ok(catalog) = validate(&bytes) {
            let _ = save(&path, &bytes);
            return Some((catalog, true));
        }
    }
    cached
}

/// TTL freshness is advisory only. A cache hit does not authenticate a publication.
pub(crate) fn cached_for_report(url: &str) -> Option<(Catalog, bool)> {
    if !https(url) {
        return None;
    }
    if gsa_model::privilege::effective_uid() != 0 {
        let (bytes, fresh) = read_cache(&cache_path(url)?)?;
        return Some((validate(&bytes).ok()?, fresh));
    }
    let output = gsa_model::privilege::build_command(std::env::current_exe().ok()?)
        .args(["--read-recipe-catalog", url, "--cached"])
        .output()
        .ok()?;
    let (&fresh, bytes) = output.stdout.split_first()?;
    if !output.status.success() || fresh > 1 || bytes.len() as u64 > LIMIT {
        return None;
    }
    Some((validate(bytes).ok()?, fresh == 1))
}

pub(crate) fn read_cached(url: &str, out: &mut dyn Write) -> Result<(), String> {
    require_unprivileged()?;
    if !https(url) {
        return Err("recipe catalog URL must use HTTPS".into());
    }
    let path = cache_path(url).ok_or("cannot resolve catalog cache directory")?;
    let (bytes, fresh) = read_cache(&path).ok_or("recipe catalog cache unavailable")?;
    validate(&bytes)?;
    out.write_all(&[u8::from(fresh)])
        .and_then(|_| out.write_all(&bytes))
        .map_err(|error| error.to_string())
}

/// Validate the publishable artifact using the same provider and cycle checks
/// as a recipe-local store.
pub(crate) fn check(path: &Path) -> Result<(), String> {
    let file = fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let data = limited(file).ok_or("cannot read recipe catalog within size limit")?;
    validate(&data).map(|_| ())
}

fn validate(data: &[u8]) -> Result<Catalog, String> {
    let catalog = decode(data).ok_or("invalid recipe catalog")?;
    catalog.project(Path::new(""))?;
    Ok(catalog)
}

#[derive(Clone)]
pub(crate) struct RecipePolicy {
    pub mode: UpdateMode,
    pub stock: Vec<String>,
    pub has_stock_mapping: bool,
    pub staged_version: Option<String>,
}

pub(crate) fn local_policies(
    root: &Path,
    topology: &gsa_topo::Topology,
    db: &gsa_recipe::RecipeDb,
    ids: impl Iterator<Item = String>,
) -> Result<BTreeMap<String, RecipePolicy>, String> {
    let mut policies = BTreeMap::new();
    for id in ids {
        let Some(row) = topology.get(&id) else {
            continue;
        };
        if crate::external::is_external_record(row) {
            continue;
        }
        let manifest = root.join(&row.path).join("gsa.toml");
        let policy =
            gsa_topo::read_recipe_declaration(&manifest).map_err(|error| error.to_string())?;
        let Some(mode) = policy.mode else { continue };
        let stock = db
            .get(&id)
            .into_iter()
            .flat_map(|info| info.pkgnames())
            .map(|output| policy.stock.get(&output).cloned().unwrap_or(output))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let staged_version = db.get(&id).and_then(|info| info.full_version().ok());
        policies.insert(
            id,
            RecipePolicy {
                mode,
                stock,
                has_stock_mapping: !policy.stock.is_empty(),
                staged_version,
            },
        );
    }
    Ok(policies)
}

impl Catalog {
    pub fn policies(&self) -> BTreeMap<String, RecipePolicy> {
        self.recipes
            .iter()
            .map(|entry| {
                let stock = entry
                    .metadata
                    .srcinfo
                    .outputs
                    .keys()
                    .map(|output| entry.stock.get(output).unwrap_or(output).clone())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                (
                    entry.metadata.id.clone(),
                    RecipePolicy {
                        mode: entry.update_mode,
                        stock,
                        has_stock_mapping: !entry.stock.is_empty(),
                        staged_version: entry.metadata.srcinfo.full_version(),
                    },
                )
            })
            .collect()
    }

    pub fn project(&self, root: &Path) -> Result<gsa_topo::ProjectConfig, String> {
        let defaults = self
            .shared
            .get("config/build-defaults.conf")
            .ok_or("recipe catalog is missing config/build-defaults.conf")?;
        let defaults = gsa_topo::parse_build_defaults(defaults, "config/build-defaults.conf")
            .map_err(|error| error.to_string())?;
        let abi_exclusions = self
            .shared
            .get("config/abi-exclusions.conf")
            .map(|exclusions| {
                gsa_topo::parse_abi_exclusions(exclusions, "config/abi-exclusions.conf")
            })
            .transpose()
            .map_err(|error| error.to_string())?
            .unwrap_or_default();
        let inspection = gsa_topo::inspect_catalog(
            self.recipes
                .iter()
                .map(|entry| entry.metadata.clone())
                .collect(),
        )
        .map_err(|error| error.to_string())?;
        if !inspection.blockers.is_empty() {
            return Err(inspection
                .blockers
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n"));
        }
        Ok(gsa_topo::ProjectConfig {
            root: root.to_path_buf(),
            topology: inspection.topology,
            defaults,
            abi_exclusions,
            sets: Vec::new(),
        })
    }

    pub fn source_metadata(&self, id: &str) -> Option<&gsa_topo::CatalogRecipe> {
        self.recipes
            .iter()
            .find(|entry| entry.metadata.id == id)
            .map(|entry| &entry.metadata)
    }

    pub fn recipe_db(
        &self,
        root: &Path,
        records: &[gsa_model::TopologyRecord],
    ) -> Result<gsa_recipe::RecipeDb, gsa_recipe::RecipeError> {
        self.recipe_db_with(root, records, &Default::default())
    }

    pub fn recipe_db_with(
        &self,
        root: &Path,
        records: &[gsa_model::TopologyRecord],
        external: &crate::external::ExternalPlan,
    ) -> Result<gsa_recipe::RecipeDb, gsa_recipe::RecipeError> {
        let source = self
            .recipes
            .iter()
            .map(|entry| (entry.metadata.id.as_str(), &entry.metadata.srcinfo))
            .collect::<BTreeMap<_, _>>();
        gsa_recipe::RecipeDb::load_with(root, records, |record| {
            Ok(external.srcinfo(record).map(str::to_owned).or_else(|| {
                source
                    .get(record.id.as_str())
                    .map(|srcinfo| srcinfo.render())
            }))
        })
    }
}

#[derive(Deserialize, Serialize)]
struct StageRequest {
    #[serde(default)]
    dialog: bool,
    #[serde(default)]
    interactive: bool,
    #[serde(default)]
    human: bool,
    #[serde(default)]
    color: bool,
    bundles: BTreeMap<String, Entry>,
    publication: Option<Publication>,
    #[serde(default)]
    external: BTreeMap<String, crate::external::Checkout>,
    #[serde(default)]
    local: BTreeMap<String, PathBuf>,
    #[serde(default)]
    local_root: Option<PathBuf>,
    workers: BTreeMap<String, String>,
    shared: BTreeMap<String, String>,
}

pub(crate) struct Staged(PathBuf);

impl Staged {
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = gsa_model::privilege::build_command("rm")
            .args(["-rf", "--"])
            .arg(&self.0)
            .status();
    }
}

pub(crate) fn resolve_for_build(url: &str, err: &mut dyn Write) -> Result<Catalog, String> {
    if crate::output::is_human() && std::env::var_os("GSA_RECIPE_CATALOG_SHA256").is_none() {
        let _ = writeln!(
            err,
            "{}",
            crate::output::line(Line::Step, "Checking recipe catalog publication")
        );
        let _ = err.flush();
    }
    load_for_build(url)
}

pub(crate) fn load_for_build(url: &str) -> Result<Catalog, String> {
    let binary = std::env::current_exe().map_err(|error| error.to_string())?;
    let output = gsa_model::privilege::build_command(binary)
        .args(["--read-recipe-catalog", url])
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let message = stderr.trim();
        let message = if crate::output::is_human() {
            message.strip_prefix("gsa: ").unwrap_or(message)
        } else {
            message
        };
        return Err(message.to_string());
    }
    if !output.stderr.is_empty() {
        for line in String::from_utf8_lossy(&output.stderr).split_inclusive('\n') {
            if let Some(message) = line.strip_prefix("gsa: replaying pinned catalog ") {
                let (text, newline) = message
                    .strip_suffix('\n')
                    .map_or((message, ""), |text| (text, "\n"));
                eprint!(
                    "{}{newline}",
                    legacy(
                        Line::Note,
                        "gsa: ",
                        format!("replaying pinned catalog {text}")
                    )
                );
            } else {
                eprint!("{line}");
            }
        }
    }
    let mut catalog = decode(&output.stdout).ok_or("invalid recipe catalog")?;
    catalog.origin = Some(url.to_owned());
    Ok(catalog)
}

pub(crate) fn read_for_build(url: &str, out: &mut dyn Write) -> Result<(), String> {
    require_unprivileged()?;
    if !https(url) {
        return Err("recipe catalog URL must use HTTPS".into());
    }
    let path = cache_path(url).ok_or("cannot resolve catalog cache directory")?;
    if let Some(pin) = std::env::var_os("GSA_RECIPE_CATALOG_SHA256") {
        let pin = pin
            .to_str()
            .filter(|value| valid_digest(value))
            .ok_or("invalid GSA_RECIPE_CATALOG_SHA256")?;
        let (bytes, _) = read_regular(&pinned_path(&path, pin), LIMIT)
            .ok_or("pinned recipe catalog is absent from the build user's cache")?;
        let catalog = decode(&bytes).ok_or("invalid pinned recipe catalog")?;
        if catalog.digest != pin {
            return Err("pinned recipe catalog SHA-256 mismatch".into());
        }
        eprintln!("gsa: replaying pinned catalog {pin}; remote freshness checks skipped. Run without GSA_RECIPE_CATALOG_SHA256 for the latest recipes.");
        return out.write_all(&bytes).map_err(|error| error.to_string());
    }
    let bytes = publication::refresh(url, &path)?;
    let catalog = decode(&bytes).ok_or("invalid recipe catalog")?;
    save(&pinned_path(&path, &catalog.digest), &bytes).map_err(|error| error.to_string())?;
    save(&path, &bytes).map_err(|error| error.to_string())?;
    out.write_all(&bytes).map_err(|error| error.to_string())
}

#[derive(Deserialize, Serialize)]
struct Publication {
    url: String,
    digest: String,
}

impl Publication {
    fn diagnose(&self, error: String) -> String {
        let detail = if std::env::var_os("GSA_RECIPE_CATALOG_SHA256").is_some() {
            "Pinned replay skipped revalidation. Start a new run without GSA_RECIPE_CATALOG_SHA256."
                .to_owned()
        } else if let Some(path) = cache_path(&self.url).filter(|_| https(&self.url)) {
            match publication::refresh(&self.url,&path) {
                Ok(bytes) if format!("{:x}",Sha256::digest(&bytes)) != self.digest =>
                    "The publication changed during this run. Start a new run to select the new catalog.".to_owned(),
                Ok(_) => "The publication is unchanged. Check the upstream bundle and manifest before retrying. Clearing the cache cannot repair a publication mismatch.".to_owned(),
                Err(reason) => format!("Cannot revalidate the publication: {reason}"),
            }
        } else {
            "Cannot resolve the publication cache.".to_owned()
        };
        format!(
            "{error}\n  Locked catalog SHA-256 {}. {detail}",
            self.digest
        )
    }
}

pub(crate) fn stage(
    catalog: Option<&Catalog>,
    ids: impl Iterator<Item = String>,
    topology: &gsa_topo::Topology,
    external: &crate::external::ExternalPlan,
    local_root: Option<&Path>,
    interactive: bool,
    err: &mut dyn Write,
) -> Result<Staged, String> {
    let entries = catalog
        .into_iter()
        .flat_map(|catalog| &catalog.recipes)
        .map(|entry| (entry.metadata.id.as_str(), entry))
        .collect::<BTreeMap<_, _>>();
    let ids = ids.collect::<BTreeSet<_>>();
    let mut bundles = BTreeMap::new();
    let mut external_checkouts = BTreeMap::new();
    let mut local = BTreeMap::new();
    let mut workers = BTreeMap::new();
    for record in &topology.records {
        let id = record.id.as_str();
        if !ids.contains(id) {
            continue;
        }
        if let Some(recipe) = external.recipes.get(id) {
            external_checkouts.insert(id.to_owned(), recipe.checkout.clone());
        } else if let Some(bundle) = entries.get(id) {
            bundles.insert(id.to_owned(), (*bundle).clone());
        } else if let Some(root) = local_root {
            local.insert(record.path.clone(), root.join(&record.path));
        } else {
            return Err(format!("recipe {id} is absent from the locked catalog"));
        }
        let mut record = record.clone();
        record.edges.clear();
        workers.insert(id.to_owned(), record.wire());
    }
    let request = StageRequest {
        dialog: true,
        interactive,
        human: crate::output::is_human(),
        color: crate::style::enabled(),
        bundles,
        publication: catalog.and_then(|catalog| {
            Some(Publication {
                url: catalog.origin.clone()?,
                digest: catalog.digest.clone(),
            })
        }),
        external: external_checkouts,
        local,
        local_root: local_root.map(Path::to_path_buf),
        workers,
        shared: catalog
            .map(|catalog| catalog.shared.clone())
            .unwrap_or_default(),
    };
    let binary = std::env::current_exe().map_err(|error| error.to_string())?;
    let mut child = gsa_model::privilege::build_command(binary)
        .arg("--stage-recipe-catalog")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|error| error.to_string())?;
    let mut input = child.stdin.take().expect("piped stdin");
    let mut output = BufReader::new(child.stdout.take().expect("piped stdout"));
    let result = (|| -> std::io::Result<StageEvent> {
        send_frame(&mut input, &request)?;
        loop {
            let event = serde_json::from_slice(&read_frame(&mut output)?)?;
            if !matches!(event, StageEvent::Confirm) {
                return Ok(event);
            }
            let yes = interactive
                && crate::prompt::confirm(
                    err,
                    &mut std::io::stdin().lock(),
                    "Proceed with this recipe archive?",
                )?;
            send_frame(&mut input, &yes)?;
        }
    })();
    // Close both pipes before waiting, including on malformed frames or prompt errors.
    drop(input);
    drop(output);
    let status = child.wait().map_err(|error| error.to_string())?;
    let path = match result.map_err(|error| format!("recipe staging: {error}"))? {
        StageEvent::Failed(message) => return Err(message),
        StageEvent::Staged(path) if status.success() => path,
        _ => return Err(format!("recipe staging failed ({status})")),
    };
    if !path.is_absolute() {
        return Err("recipe staging returned an invalid path".into());
    }
    Ok(Staged(path))
}

pub(crate) fn require_unprivileged() -> Result<(), String> {
    if gsa_model::privilege::effective_uid() == 0 {
        Err("recipe catalog I/O requires an unprivileged build user".into())
    } else {
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
enum StageEvent {
    Confirm,
    Failed(String),
    Staged(PathBuf),
}

fn send_frame(out: &mut dyn Write, value: &impl Serialize) -> std::io::Result<()> {
    out.write_all(&serde_json::to_vec(value)?)?;
    out.write_all(b"\n")?;
    out.flush()
}

fn read_frame(input: &mut impl BufRead) -> std::io::Result<Vec<u8>> {
    let mut data = Vec::new();
    input.take(LIMIT + 1).read_until(b'\n', &mut data)?;
    if data.last() == Some(&b'\n') {
        data.pop();
    }
    if data.len() as u64 > LIMIT {
        return Err(std::io::Error::other("recipe staging message too long"));
    }
    Ok(data)
}

pub(super) struct Review<'a> {
    pub interactive: bool,
    pub human: bool,
    pub color: bool,
    out: &'a mut dyn Write,
}

impl Review<'_> {
    pub fn confirm(&mut self) -> Result<bool, String> {
        if !self.interactive {
            return Ok(false);
        }
        send_frame(self.out, &StageEvent::Confirm).map_err(|e| e.to_string())?;
        let answer = read_frame(&mut std::io::stdin().lock()).map_err(|e| e.to_string())?;
        serde_json::from_slice(&answer).map_err(|e| e.to_string())
    }
}

pub(crate) fn stage_from_stdin(out: &mut dyn Write) -> Result<(), String> {
    require_unprivileged()?;
    let data = read_frame(&mut std::io::stdin().lock()).map_err(|e| e.to_string())?;
    let request: StageRequest = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
    let dialog = request.dialog;
    let mut review = Review {
        interactive: dialog && request.interactive,
        human: dialog && request.human,
        color: dialog && request.human && request.color,
        out,
    };
    match prepare_stage(request, &mut review) {
        Err(message) if dialog => {
            send_frame(out, &StageEvent::Failed(message)).map_err(|e| e.to_string())
        }
        Err(message) => Err(message),
        Ok(root) => {
            let sent = if dialog {
                send_frame(out, &StageEvent::Staged(root.clone()))
            } else {
                writeln!(out, "{}", root.display())
            };
            sent.map_err(|error| {
                let _ = fs::remove_dir_all(&root);
                error.to_string()
            })
        }
    }
}

fn prepare_stage(request: StageRequest, review: &mut Review<'_>) -> Result<PathBuf, String> {
    use std::os::unix::fs::DirBuilderExt;
    let base = cache_base()
        .ok_or("cannot resolve recipe cache directory")?
        .join("recipes");
    fs::create_dir_all(&base).map_err(|error| error.to_string())?;
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_nanos();
    let root = base.join(format!("run-{}-{nonce}", std::process::id()));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&root)
        .map_err(|error| error.to_string())?;
    if let Err(error) = populate(&root, &base, request, review) {
        let _ = fs::remove_dir_all(&root);
        return Err(error);
    }
    Ok(root)
}

pub(crate) fn read_regular(path: &Path, limit: u64) -> Option<(Vec<u8>, fs::Metadata)> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    metadata.is_file().then_some(())?;
    Some((bounded(file, limit)?, metadata))
}

const SHARED_FILES: [&str; 4] = [
    "config/build-defaults.conf",
    "config/abi-exclusions.conf",
    "lib/pgo.sh",
    "lib/cups-config",
];

fn populate(
    root: &Path,
    base: &Path,
    request: StageRequest,
    review: &mut Review<'_>,
) -> Result<(), String> {
    for (name, content) in request.shared {
        if !SHARED_FILES.contains(&name.as_str()) {
            return Err(format!("unexpected catalog shared file {name:?}"));
        }
        let path = root.join(name);
        fs::create_dir_all(path.parent().expect("catalog shared path"))
            .map_err(|error| error.to_string())?;
        fs::write(&path, content).map_err(|error| error.to_string())?;
        if path.ends_with("cups-config") {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
                .map_err(|error| error.to_string())?;
        }
    }
    fs::create_dir_all(root.join("config")).map_err(|error| error.to_string())?;
    if !root.join("config/build-defaults.conf").exists() && request.local_root.is_none() {
        fs::write(root.join("config/build-defaults.conf"), "")
            .map_err(|error| error.to_string())?;
    }
    let workers = root.join("config/workers");
    fs::create_dir(&workers).map_err(|error| error.to_string())?;
    fs::write(
        root.join("config")
            .join(gsa_model::config::RECIPE_STORE_MARKER),
        gsa_topo::WORKER_MARKER,
    )
    .map_err(|error| error.to_string())?;
    for (id, row) in request.workers {
        if !valid_id(&id) {
            return Err(format!("invalid worker recipe ID {id:?}"));
        }
        fs::write(workers.join(id), row).map_err(|error| error.to_string())?;
    }
    if let Some(local_root) = request.local_root {
        use std::os::unix::fs::symlink;
        let defaults = local_root.join("config/build-defaults.conf");
        if defaults.is_file() {
            fs::copy(defaults, root.join("config/build-defaults.conf"))
                .map_err(|error| error.to_string())?;
        }
        let library = local_root.join("lib");
        if library.is_dir() {
            symlink(library, root.join("lib")).map_err(|error| error.to_string())?;
        }
        for (relative, source) in request.local {
            let relative = Path::new(&relative);
            if !source.is_absolute()
                || relative
                    .components()
                    .any(|part| !matches!(part, std::path::Component::Normal(_)))
                || source != local_root.join(relative)
            {
                return Err("invalid local recipe staging path".into());
            }
            let target = root.join(relative);
            fs::create_dir_all(target.parent().ok_or("invalid recipe path")?)
                .map_err(|error| error.to_string())?;
            let output = Command::new("cp")
                .args(["-a", "--no-preserve=ownership", "--reflink=auto", "--"])
                .arg(&source)
                .arg(&target)
                .output()
                .map_err(|error| error.to_string())?;
            if !output.status.success() {
                return Err(format!(
                    "cannot stage {}: {}",
                    source.display(),
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
        }
    }
    for (id, recipe) in request.external {
        if !valid_id(&id) || id != recipe.base {
            return Err(format!("invalid external recipe ID {id:?}"));
        }
        let bytes = recipe.archive(base)?;
        archive::stage(
            &root.join(".gsa-external").join(&id),
            &bytes,
            &["PKGBUILD", ".SRCINFO"],
            &format!("{} {id} at {}", recipe.source.name(), recipe.commit),
            review,
        )
        .map_err(|error| format!("{id}: {error}"))?;
    }
    for (id, entry) in request.bundles {
        let bundle = &entry.bundle;
        if !valid_id(&id) || entry.metadata.id != id || !valid_bundle(bundle) {
            return Err(format!("invalid recipe bundle record for {id:?}"));
        }
        let diagnose = |error: String| {
            let detail = match &request.publication {
                Some(publication) => publication.diagnose(error),
                None => error,
            };
            format!("{id}: {detail}")
        };
        let bytes = bundle_bytes(base, bundle).map_err(diagnose)?;
        let directory = root.join("packages").join(&id);
        unpack(
            &directory,
            &bytes,
            &format!("catalog {id} SHA-256 {}", bundle.sha256),
            review,
        )
        .map_err(|error| format!("{id}: {error}"))?;
        entry
            .metadata
            .verify_staged(&directory, entry.update_mode, &entry.stock)
            .map_err(diagnose)?;
        if let Some(publication) = &request.publication {
            publication::verify_files(publication, &entry, &directory).map_err(diagnose)?;
        }
    }
    Ok(())
}

const BUNDLE_LIMIT: u64 = 128 * 1024 * 1024;
const EXPANDED_LIMIT: u64 = 256 * 1024 * 1024;

fn pinned_path(cache: &Path, digest: &str) -> PathBuf {
    cache.with_extension("pins").join(format!("{digest}.json"))
}

fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_bundle(bundle: &Bundle) -> bool {
    https(&bundle.url) && valid_digest(&bundle.sha256)
}

fn bundle_bytes(base: &Path, bundle: &Bundle) -> Result<Vec<u8>, String> {
    let path = base
        .join("bundles")
        .join(format!("{}.tar.gz", bundle.sha256));
    let digest = |bytes: &[u8]| format!("{:x}", Sha256::digest(bytes));
    let cache = match read_regular(&path, BUNDLE_LIMIT) {
        Some((bytes, _)) if digest(&bytes) == bundle.sha256 => return Ok(bytes),
        Some(_) => "corrupt cached bundle ignored",
        None => "no usable cached bundle",
    };
    let bytes = fetch(&bundle.url, "60", BUNDLE_LIMIT, &[]).map_err(|error| {
        format!(
            "cannot download recipe bundle: {error} (expected SHA-256 {}, {cache})",
            bundle.sha256
        )
    })?;
    let received = digest(&bytes);
    if received != bundle.sha256 {
        return Err(format!(
            "recipe bundle SHA-256 mismatch ({cache})\n  expected {}\n  received {received} from download",
            bundle.sha256
        ));
    }
    save(&path, &bytes).map_err(|error| error.to_string())?;
    Ok(bytes)
}

fn unpack(root: &Path, bytes: &[u8], label: &str, review: &mut Review<'_>) -> Result<(), String> {
    let mut gzip = Command::new("gzip")
        .arg("-dc")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    let mut input = gzip.stdin.take().expect("piped stdin");
    let output = gzip.stdout.take().expect("piped stdout");
    let decoded = std::thread::scope(|scope| {
        let input = scope.spawn(move || input.write_all(bytes));
        let decoded = bounded(output, EXPANDED_LIMIT);
        input.join().ok()?.ok()?;
        decoded
    });
    let status = gzip.wait().map_err(|error| error.to_string())?;
    let decoded = decoded
        .filter(|_| status.success())
        .ok_or("invalid gzip or expanded size limit exceeded")?;
    archive::stage(
        root,
        &decoded,
        &["PKGBUILD", ".SRCINFO", "gsa.toml"],
        label,
        review,
    )
}

impl Catalog {
    pub fn rebuild_targets(
        &self,
        owners: Vec<gsa_install::managed::CurrentOwner>,
        allowed: &BTreeSet<&str>,
        topology: &gsa_topo::Topology,
        conf: Option<&Path>,
        dry_run: bool,
        err: &mut dyn Write,
    ) -> Vec<String> {
        let entries: BTreeMap<_, _> = self
            .recipes
            .iter()
            .map(|entry| (entry.metadata.id.as_str(), entry))
            .collect();
        let mut targets = BTreeSet::new();
        let stock_names = owners
            .iter()
            .filter(|owner| owner.origin.is_none() && allowed.contains(owner.recipe.as_str()))
            .filter_map(|owner| {
                let entry = entries.get(owner.recipe.as_str())?;
                (entry.update_mode == UpdateMode::Stable
                    && entry.metadata.srcinfo.outputs.contains_key(&owner.name))
                .then(|| entry.stock.get(&owner.name).unwrap_or(&owner.name).clone())
            })
            .collect();
        let stock = StockVersions::new(conf, &stock_names);
        let mut revisions = BTreeMap::new();
        let mut snapshots = BTreeMap::new();
        for owner in owners.into_iter().filter(|owner| owner.origin.is_none()) {
            let Some(entry) = entries.get(owner.recipe.as_str()) else {
                let _ = writeln!(
                    err,
                    "{}",
                    legacy(
                        Line::Warning,
                        "gsa: ",
                        format!(
                            "{}: recipe {} is absent from the catalog",
                            owner.name, owner.recipe
                        )
                    )
                );
                continue;
            };
            if !allowed.contains(owner.recipe.as_str()) {
                continue;
            }
            if !entry.metadata.srcinfo.outputs.contains_key(&owner.name) {
                let _ = writeln!(
                    err,
                    "{}",
                    legacy(
                        Line::Warning,
                        "gsa: ",
                        format!(
                            "{}: catalog recipe {} no longer produces this output",
                            owner.name, owner.recipe
                        )
                    )
                );
                continue;
            }
            let result = match entry.update_mode {
                UpdateMode::Stable => {
                    let name = entry.stock.get(&owner.name).unwrap_or(&owner.name);
                    stock.reason(name, &owner.version)
                }
                UpdateMode::Devel => {
                    let mut sources = entry.metadata.srcinfo.vcs_sources().peekable();
                    if sources.peek().is_none() {
                        Err("development recipe has no indexed VCS source".into())
                    } else {
                        vcs_update_reason(sources, &owner, &mut revisions)
                    }
                }
                UpdateMode::WeeklySnapshot if dry_run => {
                    Err("weekly snapshot inputs are resolved during an update run".into())
                }
                UpdateMode::WeeklySnapshot => {
                    let reason = snapshots.entry(owner.recipe.clone()).or_insert_with(|| {
                        snapshot_reason(
                            Some(self),
                            topology,
                            None,
                            &entry.metadata.id,
                            &entry.metadata.path,
                        )
                    });
                    reason.clone().and_then(|(key, revision, mirror)| {
                        snapshot_update_reason(&owner, &key, &revision, &mirror)
                    })
                }
            };
            match result {
                Ok(Some(reason)) => {
                    let _ = writeln!(
                        err,
                        "{}",
                        legacy(
                            Line::Note,
                            "gsa: ",
                            format!("rebuild {} for {}: {reason}", owner.recipe, owner.name)
                        )
                    );
                    targets.insert(owner.recipe);
                }
                Ok(None) => {}
                Err(reason) => {
                    let _ = writeln!(
                        err,
                        "{}",
                        legacy(Line::Warning, "gsa: ", format!("{}: {reason}", owner.name))
                    );
                }
            }
        }
        targets.into_iter().collect()
    }
}

fn snapshot_reason(
    catalog: Option<&Catalog>,
    topology: &gsa_topo::Topology,
    local_root: Option<&Path>,
    id: &str,
    path: &str,
) -> Result<(String, String, PathBuf), String> {
    use gsa_recipe::freshness::vcs_source_key;
    use gsa_recipe::sync;
    let staged = stage(
        catalog,
        std::iter::once(id.to_owned()),
        topology,
        &Default::default(),
        local_root,
        false,
        &mut std::io::stderr(),
    )?;
    let dir = staged.path().join(path);
    let srcdest = gsa_model::config::resolve_srcdest().ok_or("cannot resolve SRCDEST")?;
    let boundary = sync::monday_boundary(gsa_model::epoch_now());
    let report = sync::sync_snapshot(&dir, staged.path(), &srcdest, &boundary);
    match report.outcome {
        sync::SyncOutcome::Deferred { message, .. }
        | sync::SyncOutcome::Refused { message, .. }
        | sync::SyncOutcome::Unsupported { message, .. }
        | sync::SyncOutcome::QueryFailed { message } => return Err(message),
        _ => {}
    }
    let source = sync::snapshot_source(&dir).map_err(|error| error.message())?;
    let entries =
        sync::pkgbuild_array_checked(&dir, "source").map_err(|error| error.to_string())?;
    let primary = entries
        .iter()
        .find(|item| gsa_recipe::freshness::source_vcs(item).is_some())
        .ok_or("weekly snapshot has no VCS source")?;
    Ok((
        vcs_source_key(primary),
        source.commit,
        srcdest.join(source.name),
    ))
}

struct StockVersions {
    versions:
        Result<BTreeMap<String, gsa_recipe::sync::VersionAnswer>, gsa_recipe::sync::ProviderError>,
}

impl StockVersions {
    fn new(conf: Option<&Path>, names: &BTreeSet<String>) -> Self {
        Self {
            versions: gsa_install::gates::repo_versions(conf, names),
        }
    }

    fn reason(&self, name: &str, installed: &str) -> Result<Option<String>, String> {
        use gsa_recipe::sync::VersionAnswer;
        match self.versions.as_ref().map(|versions| versions.get(name)) {
            Ok(Some(VersionAnswer::Found(value))) => stock_update_reason(name, value, installed),
            Ok(Some(VersionAnswer::UnknownName)) => Err(format!(
                "stock package {name} is absent from the sync databases"
            )),
            Ok(Some(VersionAnswer::QueryFailed(error))) => Err(error.clone()),
            Ok(None) => Err("pacman returned no readable Version field".into()),
            Err(error) => Err(error.to_string()),
        }
    }
}

fn snapshot_update_reason(
    owner: &gsa_install::managed::CurrentOwner,
    key: &str,
    revision: &str,
    mirror: &Path,
) -> Result<Option<String>, String> {
    if owner
        .vcs_revisions
        .get(key)
        .is_some_and(|previous| previous == revision)
        || owner.snapshot_commit.as_deref() == Some(revision)
    {
        return Ok(None);
    }
    if let Some(previous) = &owner.snapshot_commit {
        if !gsa_recipe::sync::snapshot_is_ancestor(mirror, previous, revision)? {
            return Err("weekly snapshot does not advance the installed pin".into());
        }
    }
    Ok(Some(format!("weekly snapshot candidate {revision}")))
}

pub(crate) fn local_rebuild_targets(
    ctx: &crate::select::Ctx<'_>,
    owners: Vec<gsa_install::managed::CurrentOwner>,
    allowed: &BTreeSet<&str>,
    conf: Option<&Path>,
    dry_run: bool,
    err: &mut dyn Write,
) -> Result<Vec<String>, String> {
    use gsa_recipe::{freshness, sync};
    let mut targets = BTreeSet::new();
    let mut revisions = BTreeMap::new();
    let mut snapshots = BTreeMap::new();
    let mut selected = Vec::new();
    let mut stock_names = BTreeSet::new();
    let mut declaration_error = None;
    for owner in owners {
        if !allowed.contains(owner.recipe.as_str()) {
            continue;
        }
        let Some(row) = ctx.project.topology.get(&owner.recipe) else {
            continue;
        };
        let Some(meta) = ctx.db.get(&owner.recipe) else {
            continue;
        };
        if !meta
            .srcinfo
            .as_ref()
            .is_some_and(|info| info.pkgnames.contains(&owner.name))
        {
            continue;
        }
        let dir = ctx.project.root.join(&row.path);
        let policy = match gsa_topo::read_recipe_declaration(&dir.join("gsa.toml")) {
            Ok(policy) => policy,
            Err(error) => {
                declaration_error = Some(error.to_string());
                break;
            }
        };
        if policy.mode == Some(UpdateMode::Stable) {
            stock_names.insert(policy.stock.get(&owner.name).unwrap_or(&owner.name).clone());
        }
        selected.push((owner, row, meta, policy));
    }
    let stock = StockVersions::new(conf, &stock_names);
    for (owner, row, meta, policy) in selected {
        let Some(info) = meta.srcinfo.as_ref() else {
            continue;
        };
        let reason = match policy.mode {
            Some(UpdateMode::Stable) => {
                let name = policy.stock.get(&owner.name).unwrap_or(&owner.name);
                stock.reason(name, &owner.version)
            }
            Some(UpdateMode::Devel) => vcs_update_reason(
                info.source
                    .iter()
                    .map(String::as_str)
                    .filter(|source| freshness::source_vcs(source).is_some()),
                &owner,
                &mut revisions,
            ),
            Some(UpdateMode::WeeklySnapshot) if dry_run => {
                Err("weekly snapshot inputs are resolved during an update run".into())
            }
            Some(UpdateMode::WeeklySnapshot) => {
                let topology = &ctx.project.topology;
                let reason = snapshots.entry(owner.recipe.clone()).or_insert_with(|| {
                    snapshot_reason(
                        None,
                        topology,
                        Some(&ctx.project.root),
                        &owner.recipe,
                        &row.path,
                    )
                });
                reason.clone().and_then(|(key, revision, mirror)| {
                    snapshot_update_reason(&owner, &key, &revision, &mirror)
                })
            }
            None => {
                let Some(version) = info.full_version() else {
                    continue;
                };
                let order = sync::vercmp(&version, &owner.version)
                    .ok_or("cannot compare staged and installed versions")?;
                Ok((order > 0).then(|| format!("{version} is newer than {}", owner.version)))
            }
        };
        match reason {
            Ok(Some(reason)) => {
                let _ = writeln!(
                    err,
                    "{}",
                    legacy(
                        Line::Note,
                        "gsa: ",
                        format!("rebuild {} for {}: {reason}", owner.recipe, owner.name)
                    )
                );
                targets.insert(owner.recipe);
            }
            Ok(None) => {}
            Err(reason) => {
                let _ = writeln!(
                    err,
                    "{}",
                    legacy(Line::Warning, "gsa: ", format!("{}: {reason}", owner.name))
                );
            }
        }
    }
    if let Some(error) = declaration_error {
        return Err(error);
    }
    Ok(targets.into_iter().collect())
}

fn stock_update_reason(
    name: &str,
    stock: &gsa_recipe::sync::VersionFields,
    installed: &str,
) -> Result<Option<String>, String> {
    use gsa_recipe::sync::{vercmp, VersionFields};

    let installed_fields = VersionFields::parse(installed).ok_or("invalid installed version")?;
    // Stock epochs can order older content ahead of an owned version.
    match vercmp(&stock.pkgver, &installed_fields.pkgver) {
        Some(order) if order < 0 => return Ok(None),
        Some(_) => {}
        None => return Err("cannot compare Arch and installed content versions".into()),
    }
    let version = stock.render();
    match vercmp(&version, installed) {
        Some(order) if order > 0 => Ok(Some(format!("{name} {version} is newer than {installed}"))),
        Some(_) => Ok(None),
        None => Err("cannot compare Arch and installed versions".into()),
    }
}

pub(crate) fn vcs_update_reason<'a>(
    sources: impl Iterator<Item = &'a str>,
    owner: &gsa_install::managed::CurrentOwner,
    revisions: &mut BTreeMap<String, Result<String, String>>,
) -> Result<Option<String>, String> {
    use gsa_recipe::freshness::{vcs_remote_revision, vcs_source_key, vcs_source_ref_info};
    for source in sources {
        let key = vcs_source_key(source);
        let Some(previous) = owner.vcs_revisions.get(&key) else {
            return Ok(Some("establish VCS revision baseline".into()));
        };
        let revision = revisions.entry(key).or_insert_with(|| {
            let source = vcs_source_ref_info(source).ok_or("invalid VCS source".to_string())?;
            vcs_remote_revision(&source, &mut |_| {}).map_err(|error| error.to_string())
        });
        match revision {
            Ok(revision) if revision != previous => {
                return Ok(Some(format!("VCS revision advanced to {revision}")))
            }
            Ok(_) => {}
            Err(error) => return Err(error.clone()),
        }
    }
    Ok(None)
}
