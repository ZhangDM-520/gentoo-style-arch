use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use gsa_model::RecipeId;
use serde::Deserialize;

use super::{FsProbe, Topology, TopologyError, parse_topology, read_file};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    version: u32,
    #[serde(default)]
    standalone: bool,
}

#[derive(Deserialize)]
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
    for category in categories {
        let dir = root.join("packages").join(category);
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

fn recipe(root: &Path, file: PathBuf, standalone: bool) -> Result<Recipe, TopologyError> {
    let manifest: Manifest =
        toml::from_str(&read_file(&file)?).map_err(|e| error(&file, e.to_string()))?;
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
    // The existing strict topology parser handles groups, tags and IDs. Keep
    // each manifest value within its own field and synthetic record.
    if path.contains(['|', '\n', '\r'])
        || RecipeId::new(&manifest.id).is_err()
        || manifest.groups.iter().chain(&manifest.tags).any(|value| {
            value.is_empty() || value.trim() != value || value.contains([',', '|', '\n', '\r'])
        })
    {
        return Err(error(&file, "invalid recipe ID, path, group or tag"));
    }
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
    let version = sections
        .full_version()
        .ok_or_else(|| error(&src, "missing package version or release"))?;
    if sections.outputs.is_empty() {
        return Err(error(&src, "missing pkgname"));
    }
    let mut requirements: BTreeSet<String> = manifest.depends.iter().cloned().collect();
    let mut provides: BTreeSet<String> = manifest.provides.iter().cloned().collect();
    let mut outputs = Vec::new();
    let base = &sections.base;
    for (output, section) in sections.outputs {
        let arches = section.get("arch").or_else(|| base.get("arch"));
        if arches.is_some_and(|arches| !arches.iter().any(|arch| matches!(*arch, "any" | "x86_64")))
        {
            continue;
        }
        if RecipeId::new(output).is_err() {
            return Err(error(&src, format!("invalid output name {output:?}")));
        }
        outputs.push(output.to_string());
        for field in ["provides", "depends", "makedepends", "checkdepends"] {
            if field == "checkdepends" && !manifest.checks {
                continue;
            }
            for key in [field.to_string(), format!("{field}_x86_64")] {
                let values = section.get(key.as_str()).or_else(|| base.get(key.as_str()));
                let target = if field == "provides" {
                    &mut provides
                } else {
                    &mut requirements
                };
                target.extend(
                    values
                        .into_iter()
                        .flatten()
                        .filter(|v| !v.is_empty())
                        .map(|v| v.to_string()),
                );
            }
        }
    }
    if outputs.is_empty() {
        return Err(error(&src, "recipe has no x86_64 output"));
    }
    Ok(Recipe {
        path: path.to_string(),
        file,
        manifest,
        outputs,
        version,
        provides,
        requirements,
    })
}

#[derive(Clone, Copy)]
enum CmpOp {
    Eq,
    Lt,
    Gt,
    Le,
    Ge,
}

struct Atom<'a> {
    name: &'a str,
    constraint: Option<(CmpOp, &'a str)>,
}

fn atom(value: &str) -> Option<Atom<'_>> {
    let (name, tail) = value.split_at(value.find(['=', '<', '>']).unwrap_or(value.len()));
    RecipeId::new(name).ok()?;
    if tail.is_empty() {
        return Some(Atom {
            name,
            constraint: None,
        });
    }
    let (prefix, op) = [
        ("<=", CmpOp::Le),
        (">=", CmpOp::Ge),
        ("=", CmpOp::Eq),
        ("<", CmpOp::Lt),
        (">", CmpOp::Gt),
    ]
    .into_iter()
    .find(|(prefix, _)| tail.starts_with(prefix))?;
    let version = &tail[prefix.len()..];
    if version.is_empty()
        || version.contains(['=', '<', '>'])
        || version.chars().any(char::is_whitespace)
    {
        return None;
    }
    Some(Atom {
        name,
        constraint: Some((op, version)),
    })
}

struct Candidate<'a> {
    id: &'a str,
    version: &'a str,
    exact: bool,
}

fn satisfies(
    version: &str,
    constraint: Option<(CmpOp, &str)>,
    comparisons: &mut BTreeMap<(String, String), i32>,
) -> Option<bool> {
    let Some((op, wanted)) = constraint else {
        return Some(true);
    };
    if version.is_empty() {
        return Some(false);
    }
    let key = (version.to_string(), wanted.to_string());
    let cmp = match comparisons.get(&key) {
        Some(&cmp) => cmp,
        None => {
            let cmp = if version == wanted {
                0
            } else {
                gsa_recipe::sync::vercmp(version, wanted)?
            };
            comparisons.insert(key, cmp);
            cmp
        }
    };
    Some(match op {
        CmpOp::Eq => cmp == 0,
        CmpOp::Lt => cmp < 0,
        CmpOp::Gt => cmp > 0,
        CmpOp::Le => cmp <= 0,
        CmpOp::Ge => cmp >= 0,
    })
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

fn resolve(
    recipes: &[Recipe],
    blockers: &mut Vec<TopologyError>,
) -> Result<Vec<BTreeMap<String, String>>, TopologyError> {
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
        let mut edges = BTreeMap::new();
        let mut used = BTreeSet::new();
        for requirement in &recipe.requirements {
            let atom = atom(requirement).ok_or_else(|| {
                error(&recipe.file, format!("invalid requirement {requirement:?}"))
            })?;
            used.insert(atom.name);
            let candidates = index.get(atom.name).map(Vec::as_slice).unwrap_or_default();
            match provider(recipe, requirement, atom, candidates, &mut comparisons) {
                Ok(Some(id)) => {
                    edges.insert(id.to_string(), requirement.clone());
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
    graph: &[BTreeMap<String, String>],
) -> Result<(), TopologyError> {
    // Iterative DFS keeps malformed or unusually deep stores off the call stack.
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
                        format!("{consumer} --{}--> {provider}", graph[pair[0]][provider])
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(error(
                    &recipes[current].file,
                    format!("dependency cycle: {steps}"),
                ));
            }
            state[next] = 1;
            stack.push((next, graph[next].iter()));
        }
    }
    Ok(())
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
    let mut topology = parse_topology(&records, &marker.to_string_lossy(), &FsProbe { root })
        .map_err(
            |err| match err.line.and_then(|line| recipes.get(line - 1)) {
                Some(recipe) => error(&recipe.file, err.message),
                None => err,
            },
        )?;
    let mut blockers = Vec::new();
    let graph = resolve(&recipes, &mut blockers)?;
    if let Err(reason) = check_cycles(&recipes, &topology, &graph) {
        blockers.push(reason);
    }
    let mut decisions = Vec::new();
    for (record, edges) in topology.records.iter_mut().zip(graph) {
        for (id, requirement) in edges {
            decisions.push(format!("{} --{requirement}--> {id}", record.id));
            record.edges.push(RecipeId::new(&id).expect("validated ID"));
        }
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
        assert!(
            store
                .load()
                .unwrap_err()
                .to_string()
                .contains("invalid recipe ID")
        );
    }

    #[test]
    fn marker_takes_precedence_and_reports_invalid_metadata() {
        let store = Store::new();
        std::fs::write(store.0.join("config/topology.conf"), "legacy malformed").unwrap();
        assert!(store.load().unwrap().records.is_empty());
        store.add("a", "unknown_key = true\n", "pkgname = a\n");
        assert!(
            store
                .load()
                .unwrap_err()
                .to_string()
                .contains("unknown_key")
        );
        std::fs::write(store.0.join("config/recipe-store.toml"), "version = 99\n").unwrap();
        assert!(
            store
                .load()
                .unwrap_err()
                .to_string()
                .contains("unsupported recipe store version 99")
        );
    }
}
