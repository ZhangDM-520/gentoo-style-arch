use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use gsa_model::RecipeId;
use gsa_recipe::dependency::{atom, satisfies, Atom, CmpOp};
use serde::{Deserialize, Serialize};

use super::{parse_topology, read_file, ConstProbe, FsProbe, RecipeProbe, Topology, TopologyError};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    version: u32,
    #[serde(default)]
    standalone: bool,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum UpdateMode {
    Stable,
    Devel,
    WeeklySnapshot,
}

#[derive(Default)]
pub struct RecipeDeclaration {
    pub mode: Option<UpdateMode>,
    pub stock: BTreeMap<String, String>,
    pub checks: bool,
    pub depends: Vec<String>,
    pub external: BTreeSet<String>,
}

pub fn read_recipe_declaration(path: &Path) -> Result<RecipeDeclaration, TopologyError> {
    let manifest = read_manifest(path)?;
    Ok(RecipeDeclaration {
        mode: manifest.update_mode,
        stock: manifest.stock,
        checks: manifest.checks,
        depends: manifest.depends,
        external: manifest.external,
    })
}

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Manifest {
    id: String,
    groups: Vec<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    checks: bool,
    #[serde(default)]
    provides: Vec<String>,
    #[serde(default)]
    depends: Vec<String>,
    #[serde(default)]
    external: BTreeSet<String>,
    #[serde(default)]
    provider_overrides: BTreeMap<String, String>,
    update_mode: Option<UpdateMode>,
    #[serde(default)]
    stock: BTreeMap<String, String>,
}

/// Recipe declarations and source metadata available without a recipe bundle.
#[derive(Clone, Deserialize, Serialize)]
pub struct CatalogRecipe {
    pub id: String,
    pub path: String,
    pub groups: Vec<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    topology: CatalogOverrides,
    pub srcinfo: CatalogSources,
}

type SourceFields = BTreeMap<String, Vec<String>>;

#[derive(Clone, Deserialize, Serialize)]
pub struct CatalogSources {
    base: SourceFields,
    pub outputs: BTreeMap<String, SourceFields>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct CatalogOverrides {
    checks: bool,
    provides: Vec<String>,
    depends: Vec<String>,
    external: BTreeSet<String>,
    provider_overrides: BTreeMap<String, String>,
}

fn borrow_fields(fields: &SourceFields) -> gsa_recipe::SrcinfoFields<'_> {
    fields
        .iter()
        .map(|(key, values)| (key.as_str(), values.iter().map(String::as_str).collect()))
        .collect()
}

impl CatalogSources {
    pub fn full_version(&self) -> Option<String> {
        gsa_recipe::SrcinfoSections {
            base: borrow_fields(&self.base),
            outputs: Vec::new(),
        }
        .full_version()
    }

    pub fn vcs_sources(&self) -> impl Iterator<Item = &str> {
        self.base
            .iter()
            .chain(self.outputs.values().flat_map(|fields| fields.iter()))
            .filter(|(key, _)| matches!(key.as_str(), "source" | "source_x86_64"))
            .flat_map(|(_, values)| values.iter().map(String::as_str))
            .filter(|source| gsa_recipe::freshness::source_vcs(source).is_some())
    }

    pub fn render(&self) -> String {
        use std::fmt::Write;
        fn fields(out: &mut String, fields: &SourceFields) {
            for (key, values) in fields {
                for value in values {
                    let _ = writeln!(out, "{key} = {value}");
                }
            }
        }

        let mut result = String::new();
        fields(&mut result, &self.base);
        for (name, section) in &self.outputs {
            let _ = writeln!(result, "pkgname = {name}");
            fields(&mut result, section);
        }
        result
    }
}

impl CatalogRecipe {
    /// Verify the archive against the same declarations used to select its dependencies.
    pub fn verify_staged(
        &self,
        directory: &Path,
        mode: UpdateMode,
        stock: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        let actual = read_manifest(&directory.join("gsa.toml")).map_err(|e| e.to_string())?;
        if actual != self.manifest(Some(mode), stock.clone()) {
            return Err("gsa.toml differs from the recipe catalog".into());
        }
        let path = directory.join(".SRCINFO");
        let text = read_file(&path).map_err(|e| e.to_string())?;
        let parsed = gsa_recipe::parse_srcinfo_sections(&text, &path.to_string_lossy())
            .map_err(|e| e.to_string())?;
        let count = parsed.outputs.len();
        let outputs: BTreeMap<_, _> = parsed.outputs.into_iter().collect();
        if parsed.base != borrow_fields(&self.srcinfo.base)
            || count != self.srcinfo.outputs.len()
            || self
                .srcinfo
                .outputs
                .iter()
                .any(|(name, fields)| outputs.get(name.as_str()) != Some(&borrow_fields(fields)))
        {
            return Err(".SRCINFO differs from the recipe catalog".into());
        }
        Ok(())
    }

    fn manifest(&self, mode: Option<UpdateMode>, stock: BTreeMap<String, String>) -> Manifest {
        Manifest {
            id: self.id.clone(),
            groups: self.groups.clone(),
            tags: self.tags.clone(),
            checks: self.topology.checks,
            provides: self.topology.provides.clone(),
            depends: self.topology.depends.clone(),
            external: self.topology.external.clone(),
            provider_overrides: self.topology.provider_overrides.clone(),
            update_mode: mode,
            stock,
        }
    }

    pub fn checks_enabled(&self) -> bool {
        self.topology.checks
    }

    pub fn extra_requirements(&self) -> &[String] {
        &self.topology.depends
    }

    pub fn uses_external_provider(&self, name: &str) -> bool {
        self.topology.external.contains(name)
    }

    fn into_recipe(self) -> Result<Recipe, TopologyError> {
        let origin = PathBuf::from(format!("manifest.json ({})", self.path));
        if self.path != format!("packages/{}", self.id) || matches!(self.id.as_str(), "." | "..") {
            return Err(error(&origin, "invalid flat recipe path"));
        }
        let sections = gsa_recipe::SrcinfoSections {
            base: borrow_fields(&self.srcinfo.base),
            outputs: self
                .srcinfo
                .outputs
                .iter()
                .map(|(name, fields)| (name.as_str(), borrow_fields(fields)))
                .collect(),
        };
        let metadata = self.manifest(None, BTreeMap::new());
        validate_fields(&origin, &self.path, &metadata)?;
        from_sections(origin.clone(), self.path, metadata, &origin, sections)
    }
}

pub fn inspect_catalog(
    rows: Vec<CatalogRecipe>,
) -> Result<super::TopologyInspection, TopologyError> {
    let recipes = rows
        .into_iter()
        .map(CatalogRecipe::into_recipe)
        .collect::<Result<Vec<_>, _>>()?;
    resolve_topology(recipes, Path::new("manifest.json"), &ConstProbe(true))
}

struct Recipe {
    file: PathBuf,
    path: String,
    manifest: Manifest,
    outputs: Vec<String>,
    version: String,
    provides: BTreeSet<String>,
    requirements: BTreeSet<String>,
}

fn error(path: &Path, message: impl Into<String>) -> TopologyError {
    TopologyError::whole(&path.to_string_lossy(), message)
}

fn discover(root: &Path, standalone: bool) -> Result<Vec<PathBuf>, TopologyError> {
    let mut recipes = Vec::new();
    let categories: &[&str] = if standalone {
        &["misc"]
    } else {
        &["core", "git", "stable"]
    };
    let packages = root.join("packages");
    let flat = (!standalone).then(|| packages.clone());
    for dir in flat
        .into_iter()
        .chain(categories.iter().map(|category| packages.join(category)))
    {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(error(&dir, e.to_string())),
        };
        for entry in entries {
            let entry = entry.map_err(|e| error(&dir, e.to_string()))?;
            if !entry
                .file_type()
                .map_err(|e| error(&entry.path(), e.to_string()))?
                .is_dir()
            {
                continue;
            }
            let file = entry.path().join("gsa.toml");
            match std::fs::symlink_metadata(&file) {
                Ok(metadata) if metadata.is_file() => recipes.push(file),
                Ok(_) => return Err(error(&file, "expected a regular recipe manifest")),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(error(&file, e.to_string())),
            }
        }
    }
    recipes.sort();
    Ok(recipes)
}

fn validate_fields(file: &Path, path: &str, manifest: &Manifest) -> Result<(), TopologyError> {
    // The existing strict topology parser handles groups, tags and IDs. Keep
    // each manifest value within its own field and synthetic record.
    if path.contains(['|', '\n', '\r'])
        || RecipeId::new(&manifest.id).is_err()
        || manifest.groups.iter().chain(&manifest.tags).any(|value| {
            value.is_empty() || value.trim() != value || value.contains([',', '|', '\n', '\r'])
        })
    {
        return Err(error(file, "invalid recipe ID, path, group or tag"));
    }
    Ok(())
}

fn read_manifest(file: &Path) -> Result<Manifest, TopologyError> {
    toml::from_str(&read_file(file)?).map_err(|err| error(file, err.to_string()))
}

fn recipe(root: &Path, file: PathBuf, standalone: bool) -> Result<Recipe, TopologyError> {
    let manifest = read_manifest(&file)?;
    let dir = file
        .parent()
        .expect("discovered recipe manifest has a parent");
    let path = dir.strip_prefix(root).expect("discovered below workspace");
    let path = path
        .to_str()
        .ok_or_else(|| error(&file, "recipe path must be UTF-8"))?;
    if !dir.join("PKGBUILD").is_file() {
        return Err(error(&file, "missing PKGBUILD"));
    }
    validate_fields(&file, path, &manifest)?;
    if standalone {
        if manifest.checks
            || !manifest.depends.is_empty()
            || !manifest.provides.is_empty()
            || !manifest.external.is_empty()
            || !manifest.provider_overrides.is_empty()
        {
            return Err(error(
                &file,
                "standalone recipes cannot override dependency resolution",
            ));
        }
        return Ok(Recipe {
            path: path.to_string(),
            file,
            manifest,
            outputs: Vec::new(),
            version: String::new(),
            provides: BTreeSet::new(),
            requirements: BTreeSet::new(),
        });
    }
    let src = dir.join(".SRCINFO");
    let text = read_file(&src)?;
    let sections = gsa_recipe::parse_srcinfo_sections(&text, &src.to_string_lossy())
        .map_err(|e| error(&src, e.to_string()))?;
    from_sections(file.clone(), path.to_string(), manifest, &src, sections)
}

fn from_sections(
    file: PathBuf,
    path: String,
    manifest: Manifest,
    src: &Path,
    sections: gsa_recipe::SrcinfoSections<'_>,
) -> Result<Recipe, TopologyError> {
    let version = sections
        .full_version()
        .ok_or_else(|| error(src, "missing package version or release"))?;
    if sections.outputs.is_empty() {
        return Err(error(src, "missing pkgname"));
    }
    if manifest.stock.iter().any(|(output, stock)| {
        !matches!(manifest.update_mode, Some(UpdateMode::Stable))
            || RecipeId::new(stock).is_err()
            || !sections.outputs.iter().any(|(name, _)| name == output)
    }) {
        return Err(error(&file, "invalid stock output mapping"));
    }
    let mut requirements: BTreeSet<String> = manifest.depends.iter().cloned().collect();
    let mut provides: BTreeSet<String> = manifest.provides.iter().cloned().collect();
    let mut outputs = Vec::new();
    let base = &sections.base;
    for (output, section) in sections.outputs {
        let arches = gsa_recipe::srcinfo_output_arches(&section, base);
        if arches.is_some_and(|arches| !arches.iter().any(|arch| matches!(*arch, "any" | "x86_64")))
        {
            continue;
        }
        if RecipeId::new(output).is_err() {
            return Err(error(src, format!("invalid output name {output:?}")));
        }
        outputs.push(output.to_string());
        provides.extend(
            gsa_recipe::srcinfo_output_values(&section, base, "provides", "x86_64")
                .map(str::to_owned),
        );
        requirements.extend(
            gsa_recipe::srcinfo_output_requirements(&section, base, "x86_64", manifest.checks)
                .map(str::to_owned),
        );
    }
    if outputs.is_empty() {
        return Err(error(src, "recipe has no x86_64 output"));
    }
    Ok(Recipe {
        path,
        file,
        manifest,
        outputs,
        version,
        provides,
        requirements,
    })
}

struct Candidate<'a> {
    id: &'a str,
    version: &'a str,
    exact: bool,
}

fn provider<'a>(
    recipe: &Recipe,
    requirement: &str,
    atom: Atom<'_>,
    candidates: &[Candidate<'a>],
    comparisons: &mut BTreeMap<(String, String), i32>,
) -> Result<Option<&'a str>, TopologyError> {
    let name = atom.name;
    let chosen = recipe.manifest.provider_overrides.get(name);
    if recipe.manifest.external.contains(name) {
        return if chosen.is_none() {
            Ok(None)
        } else {
            Err(error(
                &recipe.file,
                format!("{name} is both external and overridden"),
            ))
        };
    }
    if candidates.is_empty() && chosen.is_none() {
        return Ok(None);
    }
    let mut matching = BTreeSet::new();
    let mut exact = BTreeSet::new();
    for candidate in candidates {
        if chosen.is_some_and(|id| id != candidate.id) {
            continue;
        }
        let fits = satisfies(candidate.version, atom.constraint, comparisons).ok_or_else(|| {
            error(
                &recipe.file,
                format!("{requirement}: pacman vercmp unavailable"),
            )
        })?;
        if fits {
            matching.insert(candidate.id);
            if candidate.exact {
                exact.insert(candidate.id);
            }
        }
    }
    let preferred = if exact.is_empty() { matching } else { exact };
    if preferred.contains(recipe.manifest.id.as_str()) {
        return Ok(None);
    }
    if preferred.len() == 1 {
        return Ok(preferred.into_iter().next());
    }
    let message = if preferred.is_empty() {
        format!(
            "{requirement}: no satisfying local provider{}",
            chosen
                .map(|id| format!(" (override: {id})"))
                .unwrap_or_default()
        )
    } else {
        format!(
            "{requirement}: ambiguous local providers: {}",
            preferred.into_iter().collect::<Vec<_>>().join(", ")
        )
    };
    Err(error(&recipe.file, message))
}

pub(super) type DependencyEdges = BTreeMap<String, Vec<String>>;

fn resolve(
    recipes: &[Recipe],
    blockers: &mut Vec<TopologyError>,
) -> Result<Vec<DependencyEdges>, TopologyError> {
    let mut index = BTreeMap::<&str, Vec<Candidate<'_>>>::new();
    for recipe in recipes {
        let id = &recipe.manifest.id;
        for name in &recipe.outputs {
            index.entry(name).or_default().push(Candidate {
                id,
                version: &recipe.version,
                exact: true,
            });
        }
        for provide in &recipe.provides {
            let provide = atom(provide)
                .filter(|atom| matches!(atom.constraint, None | Some((CmpOp::Eq, _))))
                .ok_or_else(|| error(&recipe.file, format!("invalid provide {provide:?}")))?;
            index.entry(provide.name).or_default().push(Candidate {
                id,
                version: provide.constraint.map_or("", |(_, version)| version),
                exact: false,
            });
        }
    }

    let mut comparisons = BTreeMap::new();
    let mut graph = Vec::new();
    for recipe in recipes {
        let mut edges = DependencyEdges::new();
        let mut used = BTreeSet::new();
        for requirement in &recipe.requirements {
            let atom = atom(requirement).ok_or_else(|| {
                error(&recipe.file, format!("invalid requirement {requirement:?}"))
            })?;
            used.insert(atom.name);
            let candidates = index.get(atom.name).map(Vec::as_slice).unwrap_or_default();
            match provider(recipe, requirement, atom, candidates, &mut comparisons) {
                Ok(Some(id)) => {
                    edges
                        .entry(id.to_owned())
                        .or_default()
                        .push(requirement.clone());
                }
                Ok(None) => {}
                Err(reason) => blockers.push(reason),
            }
        }
        for name in recipe
            .manifest
            .external
            .iter()
            .chain(recipe.manifest.provider_overrides.keys())
        {
            if !used.contains(name.as_str()) {
                blockers.push(error(
                    &recipe.file,
                    format!("unused dependency override for {name}"),
                ));
            }
        }
        graph.push(edges);
    }
    Ok(graph)
}

fn check_cycles(
    recipes: &[Recipe],
    topology: &Topology,
    graph: &[DependencyEdges],
    blockers: &mut Vec<TopologyError>,
) {
    // Iterative DFS keeps malformed or unusually deep stores off the call stack.
    // Report a witness for each back edge without enumerating every simple cycle.
    let mut state = vec![0; recipes.len()];
    for start in 0..recipes.len() {
        if state[start] != 0 {
            continue;
        }
        state[start] = 1;
        let mut stack = vec![(start, graph[start].iter())];
        while let Some((node, edges)) = stack.last_mut() {
            let Some((target, _)) = edges.next() else {
                state[*node] = 2;
                stack.pop();
                continue;
            };
            let next = topology.index_of(target).expect("resolved recipe ID");
            if state[next] == 2 {
                continue;
            }
            if state[next] == 1 {
                let current = *node;
                let chain = stack
                    .iter()
                    .map(|(i, _)| *i)
                    .skip_while(|&i| i != next)
                    .chain(std::iter::once(next))
                    .collect::<Vec<_>>();
                let steps = chain
                    .windows(2)
                    .map(|pair| {
                        let consumer = &recipes[pair[0]].manifest.id;
                        let provider = &recipes[pair[1]].manifest.id;
                        format!(
                            "{consumer} --{}--> {provider}",
                            graph[pair[0]][provider].join(" + ")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                blockers.push(error(
                    &recipes[current].file,
                    format!("dependency cycle: {steps}"),
                ));
                continue;
            }
            state[next] = 1;
            stack.push((next, graph[next].iter()));
        }
    }
}

pub(super) fn inspect(
    root: &Path,
    marker: &Path,
    text: &str,
) -> Result<super::TopologyInspection, TopologyError> {
    let format: Marker = toml::from_str(text).map_err(|e| error(marker, e.to_string()))?;
    if format.version != 1 {
        return Err(error(
            marker,
            format!("unsupported recipe store version {}", format.version),
        ));
    }
    let recipes = discover(root, format.standalone)?
        .into_iter()
        .map(|file| recipe(root, file, format.standalone))
        .collect::<Result<Vec<_>, _>>()?;
    resolve_topology(recipes, marker, &FsProbe { root })
}

fn resolve_topology(
    recipes: Vec<Recipe>,
    origin: &Path,
    probe: &dyn RecipeProbe,
) -> Result<super::TopologyInspection, TopologyError> {
    let mut records = String::new();
    for recipe in &recipes {
        let manifest = &recipe.manifest;
        records.push_str(&format!(
            "{}|{}|{}||{}\n",
            manifest.id,
            recipe.path,
            manifest.groups.join(","),
            manifest.tags.join(",")
        ));
    }
    let mut topology =
        parse_topology(&records, &origin.to_string_lossy(), probe).map_err(|err| {
            match err.line.and_then(|line| recipes.get(line - 1)) {
                Some(recipe) => error(&recipe.file, err.message),
                None => err,
            }
        })?;
    let mut blockers = Vec::new();
    let graph = resolve(&recipes, &mut blockers)?;
    check_cycles(&recipes, &topology, &graph, &mut blockers);
    let mut decisions = Vec::new();
    for (record, edges) in topology.records.iter_mut().zip(graph) {
        for (id, requirements) in &edges {
            for requirement in requirements {
                decisions.push(format!("{} --{requirement}--> {id}", record.id));
            }
            record.edges.push(RecipeId::new(id).expect("validated ID"));
        }
        topology.requirements.insert(record.id.to_string(), edges);
    }
    Ok(super::TopologyInspection {
        topology,
        blockers,
        decisions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Store(PathBuf);

    impl Store {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "gsa-distributed-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(root.join("config")).unwrap();
            std::fs::write(root.join("config/recipe-store.toml"), "version = 1\n").unwrap();
            std::fs::write(root.join("config/build-defaults.conf"), "").unwrap();
            Self(root)
        }

        fn add(&self, id: &str, manifest: &str, srcinfo: &str) {
            let dir = self.0.join("packages/stable").join(id);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("PKGBUILD"), "exit 99\n").unwrap();
            std::fs::write(
                dir.join("gsa.toml"),
                format!("id = {id:?}\ngroups = [\"stable\"]\n{manifest}"),
            )
            .unwrap();
            std::fs::write(
                dir.join(".SRCINFO"),
                format!("pkgbase = {id}\npkgver = 2\npkgrel = 1\n{srcinfo}"),
            )
            .unwrap();
        }

        fn load(&self) -> Result<Topology, TopologyError> {
            super::super::load_project(&self.0).map(|project| project.topology)
        }
    }

    impl Drop for Store {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn staged_catalog_matches_declarations_and_split_sections() {
        let store = Store::new();
        let dir = store.0.join("packages/stable/demo");
        let declaration = "update_mode='stable'\n[provider_overrides]\ncodec='libcodec'";
        let outputs = "pkgname = z\ndepends = codec\npkgname = a";
        store.add("demo", declaration, outputs);
        let row: CatalogRecipe = toml::from_str(
            r#"
            id='demo'
            path='packages/demo'
            groups=['stable']
            [topology.provider_overrides]
            codec='libcodec'
            [srcinfo.base]
            pkgbase=['demo']
            pkgver=['2']
            pkgrel=['1']
            [srcinfo.outputs.a]
            [srcinfo.outputs.z]
            depends=['codec']
        "#,
        )
        .unwrap();
        let check = || row.verify_staged(&dir, UpdateMode::Stable, &BTreeMap::new());
        check().unwrap();
        store.add("demo", "update_mode='stable'", outputs);
        assert!(check().unwrap_err().contains("gsa.toml"));
        store.add(
            "demo",
            declaration,
            "pkgname = z\npkgname = a\ndepends = codec",
        );
        assert!(check().unwrap_err().contains(".SRCINFO"));
        store.add(
            "demo",
            declaration,
            "pkgname = z\ndepends = codec\npkgname = z\ndepends = codec",
        );
        assert!(check().unwrap_err().contains(".SRCINFO"));
    }

    #[test]
    fn resolves_split_arch_capabilities_and_build_requirements() {
        let store = Store::new();
        store.add(
            "app",
            "depends = [\"tool\"]\nchecks = true\n",
            concat!(
                "depends = base-dep\n",
                "makedepends = build-tool\n",
                "checkdepends = test-tool\n",
                "optdepends = optional\n",
                "pkgname = app\ndepends = libexample.so=2\ndepends = sibling\n",
                "pkgname = sibling\ndepends = \n",
                "pkgname = excluded\narch = aarch64\ndepends = optional\n",
            ),
        );
        store.add(
            "lib",
            "",
            concat!(
                "pkgname = library\nprovides_x86_64 = libexample.so=2\n",
                "provides_aarch64 = libexample.so=3\n",
                "pkgname = headers\n",
            ),
        );
        store.add(
            "tools",
            "provides = [\"tool\", \"build-tool\"]\n",
            "pkgname = tools\n",
        );
        store.add("test-tool", "", "pkgname = test-tool\n");
        store.add("optional", "", "pkgname = optional\n");
        store.add("base-dep", "", "pkgname = base-dep\n");
        let topo = store.load().unwrap();
        let edges: Vec<_> = topo
            .get("app")
            .unwrap()
            .edges
            .iter()
            .map(RecipeId::as_str)
            .collect();
        assert_eq!(edges, ["lib", "test-tool", "tools"]);
        let graph = gsa_graph::Graph::build(&topo.records).unwrap();
        assert!(
            graph.position(graph.index_of("lib").unwrap())
                < graph.position(graph.index_of("app").unwrap())
        );
    }

    #[test]
    fn flat_recipes_are_discovered_without_a_central_edit() {
        let store = Store::new();
        store.add(
            "library",
            "update_mode = \"stable\"\n[stock]\nlibrary = \"stock-library\"\n",
            "pkgname = library\n",
        );
        store.add("consumer", "", "pkgname = consumer\ndepends = library\n");
        for name in ["consumer", "library"] {
            std::fs::rename(
                store.0.join("packages/stable").join(name),
                store.0.join("packages").join(name),
            )
            .unwrap();
        }
        let topology = store.load().unwrap();
        let consumer = topology.get("consumer").expect("flat recipe discovered");
        assert_eq!(consumer.path, "packages/consumer");
        assert_eq!(consumer.edges[0].as_str(), "library");
    }

    #[test]
    fn skips_check_requirements_under_default_makepkg_policy() {
        let store = Store::new();
        store.add("a", "", "pkgname = a\ncheckdepends = b\n");
        store.add("b", "", "pkgname = b\n");
        assert!(store.load().unwrap().get("a").unwrap().edges.is_empty());
    }

    #[test]
    fn exact_name_and_override_have_deterministic_precedence() {
        let store = Store::new();
        store.add("a", "", "pkgname = feature\n");
        store.add("b", "", "pkgname = other\nprovides = feature\n");
        store.add("c", "", "pkgname = c\ndepends = feature\n");
        assert_eq!(
            store.load().unwrap().get("c").unwrap().edges[0].as_str(),
            "a"
        );
        store.add(
            "c",
            "[provider_overrides]\nfeature = \"b\"\n",
            "pkgname = c\ndepends = feature\n",
        );
        assert_eq!(
            store.load().unwrap().get("c").unwrap().edges[0].as_str(),
            "b"
        );
    }

    #[test]
    fn reports_ambiguity_invalid_override_and_version_mismatch() {
        let store = Store::new();
        store.add("a", "", "pkgname = a\nprovides = feature\n");
        store.add("b", "", "pkgname = b\nprovides = feature\n");
        store.add("c", "", "pkgname = c\ndepends = feature\n");
        let ambiguity = store.load().unwrap_err().to_string();
        assert!(
            ambiguity.contains("c/gsa.toml: feature: ambiguous local providers: a, b"),
            "{ambiguity}"
        );
        store.add(
            "c",
            "[provider_overrides]\nfeature = \"a\"\n",
            "pkgname = c\ndepends = feature>=2\n",
        );
        let mismatch = store.load().unwrap_err().to_string();
        assert!(
            mismatch.contains("feature>=2: no satisfying local provider (override: a)"),
            "{mismatch}"
        );
        store.add(
            "c",
            "external = [\"feature\"]\n",
            "pkgname = c\ndepends = feature>=2\n",
        );
        assert!(store.load().unwrap().get("c").unwrap().edges.is_empty());
    }

    #[test]
    fn uses_pacman_epoch_ordering() {
        let store = Store::new();
        store.add("a", "", "epoch = 2\npkgname = a\nprovides = cap=3:1\n");
        store.add(
            "c",
            "",
            "pkgname = c\ndepends = a>1:99\ndepends = cap>=2:999\n",
        );
        assert_eq!(
            store.load().unwrap().get("c").unwrap().edges[0].as_str(),
            "a"
        );
    }

    #[test]
    fn reports_cycles_and_duplicate_ids() {
        let store = Store::new();
        store.add("a", "", "pkgname = a\ndepends = b\n");
        store.add("b", "", "pkgname = b\ndepends = a\n");
        let cycle = store.load().unwrap_err().to_string();
        assert!(cycle.contains("a --b--> b, b --a--> a"), "{cycle}");
        std::fs::write(
            store.0.join("packages/stable/b/gsa.toml"),
            "id = \"a\"\ngroups = [\"stable\"]\n",
        )
        .unwrap();
        let duplicate = store.load().unwrap_err().to_string();
        assert!(
            duplicate.contains("b/gsa.toml: duplicate package id"),
            "{duplicate}"
        );
    }

    #[test]
    fn rejects_manifest_identity_that_legacy_line_trimming_could_hide() {
        let store = Store::new();
        store.add("a", "", "pkgname = a\n");
        std::fs::write(
            store.0.join("packages/stable/a/gsa.toml"),
            "id = \" a\"\ngroups = [\"stable\"]\n",
        )
        .unwrap();
        assert!(store
            .load()
            .unwrap_err()
            .to_string()
            .contains("invalid recipe ID"));
    }

    #[test]
    fn marker_takes_precedence_and_reports_invalid_metadata() {
        let store = Store::new();
        std::fs::write(store.0.join("config/topology.conf"), "legacy malformed").unwrap();
        assert!(store.load().unwrap().records.is_empty());
        store.add("a", "unknown_key = true\n", "pkgname = a\n");
        assert!(store
            .load()
            .unwrap_err()
            .to_string()
            .contains("unknown_key"));
        std::fs::write(store.0.join("config/recipe-store.toml"), "version = 99\n").unwrap();
        assert!(store
            .load()
            .unwrap_err()
            .to_string()
            .contains("unsupported recipe store version 99"));
    }
}
