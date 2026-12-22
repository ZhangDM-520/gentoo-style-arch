//! Official Arch and AUR package selection and source dependency closure.

mod checkout;

use crate::output::{legacy, Line};
pub(crate) use checkout::{approve, read, review_diff, valid_commit, Checkout};
use checkout::{checked, resolve_for_build, Resolved, Source};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::Command;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;

use crate::args::Invocation;
use crate::select::{self, Ctx, Selection};
use gsa_graph::Graph;
use gsa_install::LocalDb;
use gsa_model::{Group, RecipeId, TopologyRecord};
use gsa_recipe::dependency::{atom, satisfies, CmpOp};
use gsa_recipe::sync::vercmp;
use gsa_recipe::{parse_srcinfo_sections, srcinfo_output_arches, srcinfo_output_values};

struct Requirement<'a> {
    name: &'a str,
    constraint: Option<(CmpOp, &'a str)>,
}

impl<'a> Requirement<'a> {
    fn parse(value: &'a str) -> Result<Self, String> {
        let parsed = atom(value).ok_or_else(|| format!("invalid dependency {value:?}"))?;
        Ok(Self {
            name: parsed.name,
            constraint: parsed.constraint,
        })
    }

    fn matches(&self, name: &str, version: Option<&str>) -> Result<bool, String> {
        if self.name != name {
            return Ok(false);
        }
        satisfies(
            version.unwrap_or_default(),
            self.constraint,
            &mut BTreeMap::new(),
        )
        .ok_or_else(|| "cannot compare package versions with vercmp".into())
    }

    fn provided_by(&self, provides: &[String]) -> Result<bool, String> {
        for item in provides {
            let provide = Requirement::parse(item)?;
            let version = match provide.constraint {
                Some((CmpOp::Eq, version)) => Some(version),
                _ => None,
            };
            if self.matches(provide.name, version)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// Match the requested capability, including the version of a virtual provide.
fn installed_provider<'a>(
    db: &'a LocalDb,
    requirement: &Requirement<'_>,
    eligible: impl Fn(&str) -> bool,
) -> Result<Option<&'a str>, String> {
    if let Some(pkg) = db.get(requirement.name) {
        if eligible(&pkg.name) && requirement.matches(&pkg.name, Some(&pkg.version))? {
            return Ok(Some(&pkg.name));
        }
    }
    for pkg in db.packages() {
        if !pkg.provides.is_empty()
            && eligible(&pkg.name)
            && requirement.provided_by(&pkg.provides)?
        {
            return Ok(Some(&pkg.name));
        }
    }
    Ok(None)
}

pub(crate) fn edge_satisfied(db: &LocalDb, requirements: &[String]) -> Result<bool, String> {
    for raw in requirements {
        if installed_provider(db, &Requirement::parse(raw)?, |_| true)?.is_none() {
            return Ok(false);
        }
    }
    Ok(true)
}

struct Stock {
    name: String,
    base: String,
    version: String,
    provides: Vec<String>,
}

fn official(conf: Option<&Path>, db: &Path) -> Result<Vec<Stock>, String> {
    let mut list = Command::new("pacman-conf");
    list.arg("--repo-list");
    if let Some(conf) = conf {
        list.arg("--config").arg(conf);
    }
    let repos = checked(&mut list)?;
    let repos = std::str::from_utf8(&repos.stdout).map_err(|error| error.to_string())?;
    let mut rows = Vec::new();
    let mut names = BTreeSet::new();
    for repo in repos.lines().filter(|repo| {
        matches!(
            *repo,
            "core"
                | "extra"
                | "multilib"
                | "core-testing"
                | "extra-testing"
                | "multilib-testing"
                | "core-staging"
                | "extra-staging"
                | "multilib-staging"
        )
    }) {
        let archive = db.join("sync").join(format!("{repo}.db"));
        let output = checked(
            Command::new("bsdtar")
                .arg("-xOf")
                .arg(&archive)
                .args(["--include", "*/desc"]),
        )
        .map_err(|error| format!("{}: {error}", archive.display()))?;
        let text = std::str::from_utf8(&output.stdout).map_err(|error| error.to_string())?;
        for record in text.split("%FILENAME%\n").skip(1) {
            let field = |field| {
                record.split("\n\n").find_map(|group| {
                    let (key, values) = group.split_once('\n')?;
                    (key == field).then_some(values)
                })
            };
            let name = field("%NAME%").ok_or_else(|| format!("invalid {repo} sync record"))?;
            let version =
                field("%VERSION%").ok_or_else(|| format!("invalid {repo} sync version"))?;
            if !names.insert(name.to_owned()) {
                continue;
            }
            rows.push(Stock {
                name: name.to_owned(),
                base: field("%BASE%").unwrap_or(name).to_owned(),
                version: version.to_owned(),
                provides: field("%PROVIDES%")
                    .into_iter()
                    .flat_map(str::lines)
                    .map(str::to_owned)
                    .collect(),
            });
        }
        if text.is_empty() || !text.starts_with("%FILENAME%\n") {
            return Err(format!("cannot read {repo} sync metadata"));
        }
    }
    Ok(rows)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AurPackage {
    name: String,
    package_base: String,
    version: String,
    #[serde(default)]
    provides: Vec<String>,
}

fn aur(kind: &str, name: &str, deadline: std::time::Instant) -> Result<Vec<AurPackage>, String> {
    #[derive(Deserialize)]
    struct Response {
        #[serde(default)]
        results: Vec<AurPackage>,
        error: Option<String>,
    }
    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
    if remaining.is_zero() {
        return Err(format!(
            "AUR lookup for {name}: provider resolution timed out"
        ));
    }
    let timeout = format!("{:.3}", remaining.as_secs_f64().clamp(0.001, 30.0));
    let mut curl = gsa_model::privilege::build_command("curl");
    curl.args([
        "--fail",
        "--silent",
        "--show-error",
        "--max-time",
        &timeout,
        "--proto",
        "=https",
        "--get",
        "--data-urlencode",
        "v=5",
        "--data-urlencode",
        &format!("type={kind}"),
        "--data-urlencode",
    ]);
    if kind == "search" {
        curl.args([&format!("arg={name}"), "--data-urlencode", "by=provides"]);
    } else {
        curl.arg(format!("arg[]={name}"));
    }
    let output = checked(curl.arg("https://aur.archlinux.org/rpc"))
        .map_err(|error| format!("AUR lookup for {name}: {error}"))?;
    let result: Response = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("AUR lookup for {name}: {error}"))?;
    match result.error {
        Some(error) => Err(format!("AUR lookup for {name}: {error}")),
        None => Ok(result.results),
    }
}

fn supports_arch(
    fields: &gsa_recipe::SrcinfoFields<'_>,
    base: &gsa_recipe::SrcinfoFields<'_>,
) -> bool {
    srcinfo_output_arches(fields, base).is_some_and(|values| {
        values
            .iter()
            .any(|arch| matches!(*arch, "any") || *arch == std::env::consts::ARCH)
    })
}

fn active_output<'a, 's>(
    sections: &'s gsa_recipe::SrcinfoSections<'a>,
    output: &str,
) -> Option<&'s gsa_recipe::SrcinfoFields<'a>> {
    sections
        .outputs
        .iter()
        .find(|(name, fields)| *name == output && supports_arch(fields, &sections.base))
        .map(|(_, fields)| fields)
}

fn package_fields(
    fields: &gsa_recipe::SrcinfoFields<'_>,
    base: &gsa_recipe::SrcinfoFields<'_>,
    key: &str,
) -> Vec<String> {
    srcinfo_output_values(fields, base, key, std::env::consts::ARCH)
        .map(str::to_owned)
        .collect()
}

#[derive(Default)]
pub(crate) struct ExternalPlan {
    pub recipes: BTreeMap<String, Resolved>,
    world_error: Option<String>,
    local_db: Option<(PathBuf, gsa_install::localdb::LocalCensus)>,
    selected_world: Option<crate::world::InstalledWorld>,
    edges: BTreeMap<String, BTreeSet<String>>,
    bindings: BTreeMap<String, BTreeMap<String, String>>,
    pub outputs: BTreeMap<String, BTreeSet<String>>,
    stock_dependencies: BTreeSet<String>,
    pub catalog_selection: Option<Selection>,
}

impl ExternalPlan {
    pub fn origins(&self) -> BTreeMap<String, gsa_install::managed::RecipeOrigin> {
        self.recipes
            .iter()
            .map(|(id, recipe)| {
                let checkout = &recipe.checkout;
                let origin = gsa_install::managed::RecipeOrigin {
                    source: checkout.source.name().to_owned(),
                    base: checkout.base.clone(),
                    commit: checkout.commit.clone(),
                    dependencies: self.bindings.get(id).cloned().unwrap_or_default(),
                };
                (id.clone(), origin)
            })
            .collect()
    }

    pub fn source_lane(&self, id: &str) -> bool {
        !self.stock_dependencies.contains(id)
            && (self.recipes.contains_key(id)
                || self.edges.contains_key(id)
                || self.bindings.contains_key(id))
    }

    pub fn srcinfo(&self, row: &TopologyRecord) -> Option<&str> {
        self.recipes
            .get(row.id.as_str())
            .map(|recipe| recipe.srcinfo.as_str())
    }

    pub fn recipe_db(
        &self,
        root: &Path,
        graph: &Graph<'_>,
        catalog: Option<&crate::catalog::Catalog>,
    ) -> Result<gsa_recipe::RecipeDb, String> {
        match catalog {
            Some(catalog) => catalog.recipe_db_with(root, graph.records(), self),
            None => gsa_recipe::RecipeDb::load_overlay(root, graph.records(), |row| {
                self.srcinfo(row).map(str::to_owned)
            }),
        }
        .map_err(|error| error.to_string())
    }

    pub fn topology(&self, project: &mut gsa_topo::ProjectConfig) -> Result<(), String> {
        if self.recipes.is_empty() {
            return Ok(());
        }
        let mut rows = project.topology.records.clone();
        if rows
            .iter()
            .any(|row| Path::new(&row.path).starts_with(".gsa-external"))
        {
            return Err("local recipe path overlaps the external staging namespace".into());
        }
        for row in &mut rows {
            if let Some(edges) = self.edges.get(row.id.as_str()) {
                for id in edges {
                    if !row.edges.iter().any(|edge| edge.as_str() == id) {
                        row.edges.push(
                            RecipeId::new(id).map_err(|_| format!("invalid recipe ID {id}"))?,
                        );
                    }
                }
            }
        }
        for id in self.recipes.keys() {
            rows.push(TopologyRecord {
                id: RecipeId::new(id).map_err(|_| format!("invalid recipe ID {id}"))?,
                path: format!(".gsa-external/{id}"),
                groups: vec![Group::Misc],
                edges: self
                    .edges
                    .get(id)
                    .into_iter()
                    .flatten()
                    .map(|dep| RecipeId::new(dep).map_err(|_| format!("invalid recipe ID {dep}")))
                    .collect::<Result<_, _>>()?,
                tags: Vec::new(),
                source_line: 0,
            });
        }
        project
            .topology
            .extend_records(rows)
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    pub(crate) fn overlay_project(
        &self,
        project: &gsa_topo::ProjectConfig,
    ) -> Result<Option<gsa_topo::ProjectConfig>, String> {
        if self.recipes.is_empty() {
            return Ok(None);
        }
        let mut project = project.clone();
        self.topology(&mut project)?;
        Ok(Some(project))
    }

    pub(crate) fn overlay_db(
        &self,
        db: &gsa_recipe::RecipeDb,
        graph: &Graph<'_>,
        base_len: usize,
    ) -> Result<gsa_recipe::RecipeDb, String> {
        db.with_additional(&graph.records()[base_len..], |record| {
            Ok(self.srcinfo(record).map(str::to_owned))
        })
        .map_err(|error| error.to_string())
    }

    pub(crate) fn installed_world(
        &mut self,
        inv: &Invocation,
        graph: &Graph<'_>,
        db: &gsa_recipe::RecipeDb,
    ) -> Result<
        (
            crate::world::InstalledWorld,
            gsa_install::localdb::LocalCensus,
        ),
        String,
    > {
        use crate::world::InstalledWorld;
        if let Some(message) = self.world_error.take() {
            return Err(message);
        }
        let Some((db_root, local)) = self.local_db.take() else {
            return InstalledWorld::load(inv, graph, db);
        };
        let world = match self.selected_world.take() {
            Some(world) if self.recipes.is_empty() => world,
            Some(world) => world.with_final_graph(graph, db, local.descriptors()),
            None => InstalledWorld::from_local(inv, graph, db, &db_root, local.descriptors())?,
        };
        Ok((world, local))
    }

    pub fn add_prerequisites(&self, selection: &mut Selection, graph: &Graph<'_>) {
        let mut seen = selection
            .listed
            .iter()
            .map(|(_, id)| id.to_string())
            .collect::<BTreeSet<_>>();
        let mut pending = seen.iter().cloned().collect::<Vec<_>>();
        let mut additions = Vec::new();
        while let Some(id) = pending.pop() {
            for dep in self.edges.get(&id).into_iter().flatten() {
                if seen.insert(dep.clone()) {
                    additions.push(dep.clone());
                    pending.push(dep.clone());
                }
            }
        }
        crate::prepare::merge_prerequisites(selection, &additions, graph);
    }

    pub fn official_replay_pins(&self, inv: &Invocation) -> String {
        self.recipes
            .values()
            .filter_map(|recipe| {
                let checkout = &recipe.checkout;
                (checkout.source == Source::Official
                    && self.outputs.get(&checkout.base).is_some_and(|outputs| {
                        inv.external_targets
                            .iter()
                            .any(|target| outputs.contains(target))
                    }))
                .then(|| format!("{}={}", checkout.base, checkout.commit))
            })
            .collect::<Vec<_>>()
            .join(",")
    }

    pub fn describe(&self, selection: &Selection, err: &mut dyn Write) {
        for (_, id) in &selection.listed {
            if let Some(recipe) = self.recipes.get(id.as_str()) {
                let _ = writeln!(
                    err,
                    "{}",
                    legacy(
                        Line::Note,
                        "gsa: ",
                        format!(
                            "recipe {id} {} {} {}",
                            recipe.checkout.source.name(),
                            recipe.checkout.base,
                            recipe.checkout.commit
                        )
                    )
                );
                for (requirement, provider) in self.bindings.get(id.as_str()).into_iter().flatten()
                {
                    let _ = writeln!(
                        err,
                        "{}",
                        legacy(
                            Line::Note,
                            "gsa: ",
                            format!("recipe dependency {id} {requirement} {provider}")
                        )
                    );
                }
            }
        }
    }
}

struct Provider {
    recipe: String,
    output: String,
}

struct Resolver<'a> {
    gsa: &'a Ctx<'a>,
    catalog: Option<&'a crate::catalog::Catalog>,
    stock: Option<Vec<Stock>>,
    conf: Option<&'a Path>,
    pacman_root: &'a Path,
    installed: gsa_install::localdb::LocalCensus,
    plan: ExternalPlan,
    explicit: BTreeSet<String>,
}

impl Resolver<'_> {
    fn stock(&mut self) -> Result<&[Stock], ProviderError> {
        if self.stock.is_none() {
            self.stock =
                Some(official(self.conf, self.pacman_root).map_err(ProviderError::Operational)?);
        }
        Ok(self.stock.as_deref().expect("stock loaded"))
    }

    fn unique(
        &self,
        requirement: &str,
        mut ids: BTreeSet<String>,
    ) -> Result<Option<String>, String> {
        if ids.len() > 1 {
            let requested = ids
                .intersection(&self.explicit)
                .cloned()
                .collect::<Vec<_>>();
            if requested.len() == 1 {
                return Ok(requested.into_iter().next());
            }
            return Err(format!(
                "{requirement}: ambiguous recipe providers: {}",
                ids.into_iter().collect::<Vec<_>>().join(", ")
            ));
        }
        Ok(ids.pop_first())
    }

    fn gsa_provider(
        &self,
        requirement: &Requirement<'_>,
        curated: Option<&TopologyRecord>,
    ) -> Result<Option<Provider>, String> {
        let mut exact = BTreeMap::new();
        let mut provides = BTreeMap::new();
        for row in self.gsa.graph.records() {
            if curated.is_some_and(|consumer| !consumer.edges.contains(&row.id)) {
                continue;
            }

            let Some(srcinfo) = self.gsa_srcinfo(row.id.as_str())? else {
                if self
                    .gsa
                    .db
                    .get(row.id.as_str())
                    .is_some_and(|meta| meta.pkgnames().iter().any(|name| name == requirement.name))
                    && requirement.matches(requirement.name, None)?
                {
                    exact.insert(row.id.to_string(), requirement.name.to_owned());
                }
                continue;
            };
            let sections =
                parse_srcinfo_sections(&srcinfo, &row.path).map_err(|error| error.to_string())?;
            let version = sections.full_version();
            for (name, fields) in &sections.outputs {
                if !supports_arch(fields, &sections.base) {
                    continue;
                }
                if requirement.matches(name, version.as_deref())? {
                    exact.insert(row.id.to_string(), (*name).to_owned());
                }
                if requirement.provided_by(&package_fields(fields, &sections.base, "provides"))? {
                    provides
                        .entry(row.id.to_string())
                        .or_insert_with(|| (*name).to_owned());
                }
            }
        }
        let mut candidates = if exact.is_empty() { provides } else { exact };
        let id = self.unique(requirement.name, candidates.keys().cloned().collect())?;
        Ok(id.and_then(|recipe| {
            candidates
                .remove(&recipe)
                .map(|output| Provider { recipe, output })
        }))
    }

    fn gsa_srcinfo(&self, id: &str) -> Result<Option<String>, String> {
        if let Some(catalog) = self.catalog {
            return Ok(catalog
                .source_metadata(id)
                .map(|recipe| recipe.srcinfo.render()));
        }
        let Some(row) = self.gsa.project.topology.get(id) else {
            return Ok(None);
        };
        let path = self.gsa.project.root.join(&row.path).join(".SRCINFO");
        gsa_model::read::optional(&path).map_err(|error| format!("{}: {error}", path.display()))
    }

    fn stock_satisfies(&mut self, requirement: &Requirement<'_>) -> Result<bool, ProviderError> {
        for pkg in self.stock()? {
            if requirement.matches(&pkg.name, Some(&pkg.version))?
                || requirement.provided_by(&pkg.provides)?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn external(
        &mut self,
        requirement: &Requirement<'_>,
        exclude_base: Option<&str>,
    ) -> Result<Provider, ProviderError> {
        let candidates = self
            .stock()?
            .iter()
            .filter(|pkg| Some(pkg.base.as_str()) != exclude_base);
        let mut official = BTreeMap::new();
        for pkg in candidates {
            if requirement.matches(&pkg.name, Some(&pkg.version))? {
                let (base, version, name) =
                    (pkg.base.clone(), pkg.version.clone(), pkg.name.clone());
                return self.fetch(Source::Official, &base, Some(&version), &name, requirement);
            }
            if requirement.provided_by(&pkg.provides)? {
                official
                    .entry(pkg.base.clone())
                    .or_insert_with(|| (pkg.version.clone(), pkg.name.clone()));
            }
        }
        if let Some(base) = self.unique(requirement.name, official.keys().cloned().collect())? {
            let (version, name) = &official[&base];
            return self.fetch(Source::Official, &base, Some(version), name, requirement);
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        for pkg in aur("info", requirement.name, deadline).map_err(ProviderError::Operational)? {
            if Some(pkg.package_base.as_str()) != exclude_base
                && requirement.matches(&pkg.name, Some(&pkg.version))?
            {
                return self.fetch(Source::Aur, &pkg.package_base, None, &pkg.name, requirement);
            }
        }
        if let Some(provider) = self.selected_aur_provider(requirement, exclude_base)? {
            return Ok(provider);
        }
        let mut candidates = BTreeMap::new();
        for candidate in
            aur("search", requirement.name, deadline).map_err(ProviderError::Operational)?
        {
            for pkg in aur("info", &candidate.name, deadline).map_err(ProviderError::Operational)? {
                if Some(pkg.package_base.as_str()) != exclude_base
                    && requirement.provided_by(&pkg.provides)?
                {
                    candidates.insert(pkg.package_base, pkg.name);
                }
            }
        }
        let base = self
            .unique(requirement.name, candidates.keys().cloned().collect())?
            .ok_or_else(|| match exclude_base {
                Some(base) => format!(
                    "{base}: build prerequisite {} needs an installed or independent provider",
                    requirement.name
                ),
                None => format!("no recipe satisfies {}", requirement.name),
            })?;
        self.fetch(Source::Aur, &base, None, &candidates[&base], requirement)
    }

    fn fetch(
        &mut self,
        source: Source,
        base: &str,
        version: Option<&str>,
        output: &str,
        requirement: &Requirement<'_>,
    ) -> Result<Provider, ProviderError> {
        if self.gsa.graph.index_of(base).is_some() {
            return Err(
                format!("external package base {base} collides with a GSA recipe ID").into(),
            );
        }
        if !self.plan.recipes.contains_key(base) {
            let recipe = resolve_for_build(source, base, version).map_err(|error| {
                ProviderError::Operational(format!("{} {base}: {error}", source.name()))
            })?;
            self.plan.recipes.insert(base.to_owned(), recipe);
        }
        let recipe = &self.plan.recipes[base];
        if recipe.checkout.source != source {
            return Err(format!(
                "{base}: selected from both {} and {}",
                recipe.checkout.source.name(),
                source.name()
            )
            .into());
        }
        let sections =
            parse_srcinfo_sections(&recipe.srcinfo, base).map_err(|error| error.to_string())?;
        if sections
            .base
            .get("pkgbase")
            .and_then(|v| v.first())
            .copied()
            != Some(base)
        {
            return Err(format!("{base}: recipe metadata has a different package base").into());
        }
        let fields = active_output(&sections, output).ok_or_else(|| {
            format!("{base}: recipe metadata does not describe {output} on this architecture")
        })?;
        let actual = sections
            .full_version()
            .ok_or_else(|| format!("{base}: missing recipe version"))?;
        let provides = package_fields(fields, &sections.base, "provides");
        if !requirement.matches(output, Some(&actual))? && !requirement.provided_by(&provides)? {
            return Err(format!(
                "{base}: fetched output {output} cannot satisfy {}",
                requirement.name
            )
            .into());
        }
        if let Some(version) = version {
            if vercmp(&actual, version) != Some(0) {
                return Err(format!(
                    "{base}: official recipe version {actual} differs from sync version {version}"
                )
                .into());
            }
        }
        self.plan
            .outputs
            .entry(base.to_owned())
            .or_default()
            .insert(output.to_owned());
        Ok(Provider {
            recipe: base.to_owned(),
            output: output.to_owned(),
        })
    }

    fn selected_aur_provider(
        &self,
        requirement: &Requirement<'_>,
        exclude_base: Option<&str>,
    ) -> Result<Option<Provider>, String> {
        let mut candidates = BTreeMap::new();
        for (id, outputs) in &self.plan.outputs {
            let recipe = &self.plan.recipes[id];
            if Some(id.as_str()) == exclude_base || recipe.checkout.source != Source::Aur {
                continue;
            }
            let sections =
                parse_srcinfo_sections(&recipe.srcinfo, id).map_err(|error| error.to_string())?;
            let version = sections.full_version();
            for (name, fields) in &sections.outputs {
                if outputs.contains(*name)
                    && (requirement.matches(name, version.as_deref())?
                        || requirement.provided_by(&package_fields(
                            fields,
                            &sections.base,
                            "provides",
                        ))?)
                {
                    candidates
                        .entry(id.clone())
                        .or_insert_with(|| (*name).to_owned());
                }
            }
        }
        let recipe = self.unique(requirement.name, candidates.keys().cloned().collect())?;
        Ok(recipe.and_then(|recipe| {
            candidates
                .remove(&recipe)
                .map(|output| Provider { recipe, output })
        }))
    }

    fn requirements(&mut self, id: &str, visited: &mut BTreeSet<String>) -> Result<(), PlanError> {
        let external = self.plan.recipes.get(id);
        let flat_workspace = gsa_model::config::is_flat_recipe_store(&self.gsa.project.root)
            && !self.gsa.project.root.as_os_str().is_empty();
        let curated = if external.is_none() && (self.catalog.is_some() || flat_workspace) {
            self.gsa.project.topology.get(id)
        } else {
            None
        };
        let catalog_metadata = self.catalog.and_then(|catalog| catalog.source_metadata(id));
        let local_metadata = if let Some(row) = curated.filter(|_| self.catalog.is_none()) {
            let path = self.gsa.project.root.join(&row.path).join("gsa.toml");
            Some(gsa_topo::read_recipe_declaration(&path).map_err(|error| error.to_string())?)
        } else {
            None
        };

        let local_srcinfo;
        let (srcinfo, check) = if let Some(recipe) = external {
            (recipe.srcinfo.as_str(), true)
        } else {
            let row = self
                .gsa
                .project
                .topology
                .get(id)
                .ok_or_else(|| format!("missing recipe {id}"))?;
            local_srcinfo = self.gsa_srcinfo(id)?.ok_or_else(|| {
                format!("{id}: need committed .SRCINFO to resolve source dependencies")
            })?;
            let checks = catalog_metadata.is_some_and(|recipe| recipe.checks_enabled())
                || local_metadata.as_ref().is_some_and(|recipe| recipe.checks);
            // Curated edges are resolved per requirement below. Only legacy
            // ordering edges lack atoms and need an output-name fallback.
            if curated.is_none() {
                self.plan.edges.entry(id.to_owned()).or_default().extend(
                    row.edges
                        .iter()
                        .filter(|dep| {
                            self.gsa.db.get(dep.as_str()).is_some_and(|meta| {
                                meta.pkgnames()
                                    .iter()
                                    .all(|name| self.installed.descriptors().get(name).is_none())
                            })
                        })
                        .map(ToString::to_string),
                );
            }
            (local_srcinfo.as_str(), checks)
        };
        let sections = parse_srcinfo_sections(srcinfo, id).map_err(|error| error.to_string())?;
        let extra_requirements = catalog_metadata
            .map(|recipe| recipe.extra_requirements())
            .or_else(|| {
                local_metadata
                    .as_ref()
                    .map(|recipe| recipe.depends.as_slice())
            })
            .unwrap_or_default();
        let first_visit = visited.is_empty();
        let mut runtime = BTreeSet::new();
        let mut build = BTreeSet::new();
        let selected = self.plan.outputs.get(id);
        let mut own = Vec::new();
        let version = sections
            .full_version()
            .ok_or_else(|| format!("{id}: missing recipe version"))?;
        for (output, fields) in &sections.outputs {
            if !supports_arch(fields, &sections.base) {
                continue;
            }
            let mut capabilities = vec![format!("{output}={version}")];
            capabilities.extend(package_fields(fields, &sections.base, "provides"));
            own.push(((*output).to_owned(), capabilities));
            // All compatible splits share one build. Runtime dependencies
            // belong only to the selected outputs and their sibling closure.
            if first_visit {
                build.extend(
                    gsa_recipe::srcinfo_build_requirements(
                        fields,
                        &sections.base,
                        std::env::consts::ARCH,
                        check,
                    )
                    .map(str::to_owned),
                );
            }
            if selected.is_none_or(|outputs| outputs.contains(*output))
                && visited.insert((*output).to_owned())
            {
                runtime.extend(package_fields(fields, &sections.base, "depends"));
            }
        }
        if own.is_empty() {
            return Err(format!("{id}: no outputs for {}", std::env::consts::ARCH).into());
        }
        runtime.extend(extra_requirements.iter().cloned());
        for raw in runtime.union(&build).cloned() {
            let requirement = Requirement::parse(&raw).map_err(|error| format!("{id}: {error}"))?;
            let mut own_provider = None;
            for (output, capabilities) in &own {
                if requirement.provided_by(capabilities)? {
                    if output == requirement.name {
                        own_provider = Some(output.clone());
                        break;
                    }
                    own_provider.get_or_insert_with(|| output.clone());
                }
            }
            // A sibling archive cannot supply a tool before this build.
            // Resolve shared tools independently even on a runtime overlap.
            let needs_tool = build.contains(&raw) && self.plan.recipes.contains_key(id);
            if let Some(output) = own_provider.filter(|_| runtime.contains(&raw) || !needs_tool) {
                if let Some(outputs) = self.plan.outputs.get_mut(id) {
                    outputs.insert(output.clone());
                }
                if !needs_tool {
                    // A later runtime edge must preserve the tool used to
                    // build this base. Runtime truth comes from the archive.
                    self.plan
                        .bindings
                        .entry(id.to_owned())
                        .or_default()
                        .entry(raw)
                        .or_insert(output);
                    continue;
                }
            }
            let local_provider = if catalog_metadata
                .is_some_and(|recipe| recipe.uses_external_provider(requirement.name))
                || local_metadata
                    .as_ref()
                    .is_some_and(|recipe| recipe.external.contains(requirement.name))
            {
                None
            } else {
                self.gsa_provider(&requirement, curated)?
            };
            if !local_provider
                .as_ref()
                .is_some_and(|provider| self.explicit.contains(&provider.recipe))
            {
                if let Some(installed) =
                    installed_provider(self.installed.descriptors(), &requirement, |name| {
                        !self.plan.outputs.iter().any(|(base, outputs)| {
                            (!needs_tool || base != id) && outputs.contains(name)
                        })
                    })?
                {
                    self.plan
                        .bindings
                        .entry(id.to_owned())
                        .or_default()
                        .insert(raw, installed.to_owned());
                    continue;
                }
            }
            let provider = if let Some(provider) = local_provider {
                provider
            } else {
                // makepkg can install stock dependencies from .SRCINFO, but
                // it cannot see GSA-only requirements.
                if curated.is_some()
                    && !extra_requirements.contains(&raw)
                    && self.stock_satisfies(&requirement).map_err(|error| {
                        error.into_plan(|message| format!("{id}: {raw}: {message}"))
                    })?
                {
                    self.plan.stock_dependencies.insert(id.to_owned());
                    continue;
                }
                self.external(&requirement, needs_tool.then_some(id))
                    .map_err(|error| error.into_plan(|message| format!("{id}: {raw}: {message}")))?
            };
            self.plan
                .bindings
                .entry(id.to_owned())
                .or_default()
                .insert(raw, provider.output);
            if provider.recipe != id {
                self.plan
                    .edges
                    .entry(id.to_owned())
                    .or_default()
                    .insert(provider.recipe);
            }
        }
        Ok(())
    }
}

pub(crate) fn is_external_record(record: &TopologyRecord) -> bool {
    Path::new(&record.path).starts_with(".gsa-external")
}

fn missing_targets<'a>(
    ctx: &'a Ctx<'_>,
    inv: &'a Invocation,
) -> impl Iterator<Item = Result<(usize, String), select::SelectError>> + 'a {
    inv.targets
        .iter()
        .enumerate()
        .filter_map(|(index, target)| {
            let error = select::resolve_ref(ctx, target, 0).err()?;
            if error.unknown
                && crate::catalog::valid_id(target)
                && ctx.db.by_pkgname(target).is_none()
            {
                Some(Ok((index, target.clone())))
            } else {
                Some(Err(error))
            }
        })
}

pub(crate) fn has_missing_targets(ctx: &Ctx<'_>, inv: &Invocation) -> bool {
    // Keep the usage preflight when the first unresolved target is a local refusal.
    matches!(missing_targets(ctx, inv).next(), Some(Ok(_)))
}

#[derive(Default)]
pub(crate) struct Updates {
    by_output: BTreeMap<String, Resolved>,
}

impl Updates {
    pub fn targets(&self) -> impl Iterator<Item = &String> {
        self.by_output.keys()
    }

    pub fn contains_recipe(&self, id: &str) -> bool {
        self.by_output
            .values()
            .any(|recipe| recipe.checkout.base == id)
    }

    pub fn discover(
        owners: &[gsa_install::managed::CurrentOwner],
        conf: Option<&Path>,
        root: &Path,
        err: &mut dyn Write,
    ) -> Result<Self, String> {
        let stock = if owners.iter().any(|owner| {
            owner
                .origin
                .as_ref()
                .is_some_and(|origin| origin.source == Source::Official.name())
        }) {
            official(conf, root)?
        } else {
            Vec::new()
        };
        let mut updates = Self::default();
        let mut revisions = BTreeMap::new();
        let mut resolved = BTreeMap::<(String, String, Option<String>), Resolved>::new();
        for owner in owners {
            let Some(origin) = &owner.origin else {
                continue;
            };
            let (source, version) = match origin.source.as_str() {
                "official" => {
                    let Some(stock) = stock
                        .iter()
                        .find(|pkg| pkg.name == owner.name && pkg.base == origin.base)
                    else {
                        let _ = writeln!(
                            err,
                            "{}", legacy(Line::Warning, "gsa: ", format!("{}: official source output is absent from sync metadata for {}",
                            owner.name, origin.base)));
                        continue;
                    };
                    let order = vercmp(&stock.version, &owner.version).ok_or_else(|| {
                        format!("{}: cannot compare installed and sync versions", owner.name)
                    })?;
                    if order <= 0 {
                        continue;
                    }
                    (Source::Official, Some(stock.version.clone()))
                }
                "aur" => (Source::Aur, None),
                source => return Err(format!("{}: unknown recorded source {source}", owner.name)),
            };
            let key = (origin.source.clone(), origin.base.clone(), version.clone());
            if !resolved.contains_key(&key) {
                resolved.insert(
                    key.clone(),
                    resolve_for_build(source, &origin.base, version.as_deref())
                        .map_err(|error| format!("{}: {error}", owner.name))?,
                );
            }
            let recipe = &resolved[&key];
            let sections = parse_srcinfo_sections(&recipe.srcinfo, &origin.base)
                .map_err(|error| error.to_string())?;
            let Some(fields) = active_output(&sections, &owner.name) else {
                let _ = writeln!(
                    err,
                    "{}",
                    legacy(
                        Line::Warning,
                        "gsa: ",
                        format!(
                            "{}: {} no longer produces this output on {}",
                            owner.name,
                            origin.base,
                            std::env::consts::ARCH
                        )
                    )
                );
                continue;
            };
            let reason = if source == Source::Official || recipe.checkout.commit != origin.commit {
                format!("{} at {}", source.name(), recipe.checkout.commit)
            } else {
                let sources =
                    srcinfo_output_values(fields, &sections.base, "source", std::env::consts::ARCH)
                        .filter(|source| gsa_recipe::freshness::source_vcs(source).is_some());
                match crate::catalog::vcs_update_reason(sources, owner, &mut revisions) {
                    Ok(Some(reason)) => reason,
                    Ok(None) => continue,
                    Err(reason) => {
                        let _ = writeln!(
                            err,
                            "{}",
                            legacy(Line::Error, "gsa: ", format!("{}: {reason}", owner.name))
                        );
                        continue;
                    }
                }
            };
            let _ = writeln!(
                err,
                "{}",
                legacy(
                    Line::Step,
                    "gsa: ",
                    format!("rebuild {} from {reason}", owner.name)
                )
            );
            updates.by_output.insert(owner.name.clone(), recipe.clone());
        }
        Ok(updates)
    }
}

pub(crate) const OFFICIAL_REPLAY_PINS: &str = "GSA_OFFICIAL_RECIPE_PINS";

fn verify_official_replay(plan: &ExternalPlan) -> Result<(), String> {
    let Some(pins) = std::env::var_os(OFFICIAL_REPLAY_PINS) else {
        return Ok(());
    };
    let pins = pins.to_str().ok_or("invalid official recipe replay pins")?;
    let mut seen = BTreeSet::new();
    for pin in pins.split(',') {
        let (base, commit) = pin
            .split_once('=')
            .ok_or("invalid official recipe replay pin")?;
        if !crate::catalog::valid_id(base) || !valid_commit(commit) || !seen.insert(base) {
            return Err(format!("invalid official recipe replay pin {pin:?}"));
        }
        match plan.recipes.get(base) {
            Some(recipe)
                if recipe.checkout.source == Source::Official
                    && recipe.checkout.commit == commit => {}
            _ => {
                return Err(format!(
                    "official recipe {base} no longer resolves to pinned commit {commit}"
                ))
            }
        }
    }
    Ok(())
}

enum ProviderError {
    Usage(String),
    Operational(String),
}

impl From<String> for ProviderError {
    fn from(message: String) -> Self {
        Self::Usage(message)
    }
}

impl ProviderError {
    fn into_plan(self, context: impl FnOnce(String) -> String) -> PlanError {
        match self {
            Self::Usage(message) => context(message).into(),
            Self::Operational(message) => PlanError::operational(context(message)),
        }
    }
}

impl From<ProviderError> for PlanError {
    fn from(error: ProviderError) -> Self {
        error.into_plan(std::convert::identity)
    }
}

pub(crate) struct PlanError(pub crate::exit::Exit);

impl PlanError {
    fn operational(message: String) -> Self {
        use crate::exit::{Exit, Refusal, RefusalClass};
        Self(Exit::Refuse(Refusal::noted(
            RefusalClass::StartupRefused,
            vec![format!("gsa: {message}")],
        )))
    }
}

impl From<String> for PlanError {
    fn from(message: String) -> Self {
        Self(crate::exit::Exit::Usage(message))
    }
}

pub(crate) fn plan_project(
    project: &gsa_topo::ProjectConfig,
    root: &Path,
    catalog: Option<&crate::catalog::Catalog>,
    user_sets: &[(String, Vec<String>)],
    inv: &mut Invocation,
    updates: &Updates,
    menu: &mut dyn Write,
) -> Result<ExternalPlan, PlanError> {
    let graph = Graph::build(&project.topology.records).map_err(|error| error.to_string())?;
    let db = ExternalPlan::default().recipe_db(root, &graph, catalog)?;
    plan_context(
        &Ctx {
            project,
            graph: &graph,
            db: &db,
            user_sets: user_sets.to_vec(),
        },
        inv,
        catalog,
        updates,
        menu,
    )
}

pub(crate) fn plan_context(
    ctx: &Ctx<'_>,
    inv: &mut Invocation,
    catalog: Option<&crate::catalog::Catalog>,
    updates: &Updates,
    menu: &mut dyn Write,
) -> Result<ExternalPlan, PlanError> {
    let result = plan(ctx, inv, catalog, updates, menu)?;
    verify_official_replay(&result)?;
    Ok(result)
}

fn plan(
    ctx: &Ctx<'_>,
    inv: &mut Invocation,
    catalog: Option<&crate::catalog::Catalog>,
    updates: &Updates,
    menu: &mut dyn Write,
) -> Result<ExternalPlan, PlanError> {
    let missing = missing_targets(ctx, inv)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| PlanError(error.into_exit()))?;
    for (index, target) in inv.targets.iter().enumerate() {
        if updates.by_output.contains_key(target) && !missing.iter().any(|(idx, _)| *idx == index) {
            return Err(format!(
                "{target}: recorded external update conflicts with current GSA target resolution"
            )
            .into());
        }
    }
    let named_locally = missing.is_empty();
    // A curated leaf plan is exact. External roots still require their
    // source lanes, including when a mixed selection requests --leaf.
    if inv.leaf && named_locally {
        return Ok(ExternalPlan::default());
    }
    let conf = inv.config.as_deref().map(Path::new);
    let (root, installed) = match crate::world::InstalledWorld::load_local(inv) {
        Ok(world) => world,
        Err(message) if named_locally && !inv.leaf => {
            return Ok(ExternalPlan {
                world_error: Some(message),
                ..ExternalPlan::default()
            });
        }
        Err(message) => return Err(PlanError::operational(message)),
    };
    let mut resolver = Resolver {
        gsa: ctx,
        catalog,
        stock: None,
        conf,
        pacman_root: &root,
        installed,
        plan: ExternalPlan::default(),
        explicit: BTreeSet::new(),
    };
    for target in &inv.targets {
        if !target.starts_with('@') {
            if let Ok((indices, _)) = select::resolve_ref(ctx, target, 0) {
                resolver.explicit.extend(
                    indices
                        .iter()
                        .map(|&index| ctx.graph.record(index).id.to_string()),
                );
            }
        }
    }
    let original_targets = inv.targets.clone();
    for (index, target) in missing {
        let requirement = Requirement::parse(&target)?;
        if let Some(recipe) = updates.by_output.get(&target) {
            let checkout = &recipe.checkout;
            let version = if checkout.source == Source::Official {
                Some(
                    resolver
                        .stock()?
                        .iter()
                        .find(|pkg| pkg.name == target && pkg.base == checkout.base)
                        .ok_or_else(|| {
                            format!("{target}: official source changed during update planning")
                        })?
                        .version
                        .clone(),
                )
            } else {
                None
            };
            resolver
                .plan
                .recipes
                .insert(checkout.base.clone(), recipe.clone());
            inv.targets[index] = resolver
                .fetch(
                    checkout.source,
                    &checkout.base,
                    version.as_deref(),
                    &target,
                    &requirement,
                )?
                .recipe;
        } else {
            inv.targets[index] = match resolver.gsa_provider(&requirement, None)? {
                Some(provider) => provider.recipe,
                None => resolver.external(&requirement, None)?.recipe,
            };
        }
        resolver.explicit.insert(inv.targets[index].clone());
    }
    let catalog_selection = {
        // Resolve anchors against the named recipes before adding inferred edges.
        let project = resolver.plan.overlay_project(ctx.project)?;
        let graph = project
            .as_ref()
            .map(|project| {
                Graph::build(&project.topology.records).map_err(|error| error.to_string())
            })
            .transpose()?;
        let db = graph
            .as_ref()
            .map(|graph| {
                resolver
                    .plan
                    .overlay_db(ctx.db, graph, ctx.graph.records().len())
            })
            .transpose()?;
        let project = project.as_ref().unwrap_or(ctx.project);
        let graph = graph.as_ref().unwrap_or(ctx.graph);
        let db = db.as_ref().unwrap_or(ctx.db);
        let world = if inv.leaf {
            None
        } else {
            match crate::world::InstalledWorld::from_local(
                inv,
                graph,
                db,
                &root,
                resolver.installed.descriptors(),
            ) {
                Ok(world) => Some(world),
                Err(message) if named_locally => {
                    return Ok(ExternalPlan {
                        world_error: Some(message),
                        ..ExternalPlan::default()
                    });
                }
                Err(message) => return Err(PlanError::operational(message)),
            }
        };
        resolver.plan.selected_world = world;
        Some(
            select::build_selection_for_build(
                &Ctx {
                    project,
                    graph,
                    db,
                    user_sets: ctx.user_sets.clone(),
                },
                &inv.targets,
                &inv.ranges,
                inv.leaf,
                menu,
                crate::prompt::interactive(inv.machine_requested()),
                resolver.plan.selected_world.as_ref(),
            )
            .map_err(|error| PlanError(error.into_exit()))?,
        )
    };
    let roots = match &catalog_selection {
        Some(selection) => selection
            .listed
            .iter()
            .map(|(_, id)| id.to_string())
            .collect(),
        None => resolver.plan.recipes.keys().cloned().collect::<Vec<_>>(),
    };
    // Another consumer can select an additional split after its base was
    // visited. Walk each newly selected output once, including sibling cycles.
    let mut walked = BTreeMap::<String, BTreeSet<String>>::new();
    loop {
        let next = roots
            .iter()
            .chain(resolver.plan.edges.values().flatten())
            .find(|id| match walked.get(*id) {
                None => true,
                Some(done) => resolver
                    .plan
                    .outputs
                    .get(*id)
                    .is_some_and(|outputs| !outputs.is_subset(done)),
            })
            .cloned();
        let Some(id) = next else { break };
        resolver.requirements(&id, walked.entry(id.clone()).or_default())?;
    }
    if !resolver.plan.recipes.is_empty() || inv.targets != original_targets {
        inv.external_targets = original_targets;
    }
    let Resolver {
        mut plan,
        installed,
        ..
    } = resolver;
    plan.catalog_selection = catalog_selection;
    plan.local_db = Some((root, installed));
    Ok(plan)
}

impl ExternalPlan {
    pub fn authorize(
        &self,
        selection: &Selection,
        inv: &mut Invocation,
        err: &mut dyn Write,
    ) -> Result<(), String> {
        let mut approved_pins = BTreeMap::new();
        for (_, id) in &selection.listed {
            let Some(recipe) = self.recipes.get(id.as_str()) else {
                continue;
            };
            let checkout = &recipe.checkout;
            if !matches!(checkout.source, Source::Aur) {
                continue;
            }
            let base = checkout.base.as_str();
            let commit = checkout.commit.as_str();
            if let Some(pin) = inv.aur_pins.get(base) {
                if pin != commit {
                    return Err(format!(
                        "AUR {base}: pinned commit {pin} differs from resolved {commit}"
                    ));
                }
                continue;
            }
            if recipe.approved {
                approved_pins.insert(base.to_owned(), commit.to_owned());
                continue;
            }
            if !crate::prompt::interactive(inv.machine_requested()) {
                return Err(format!("AUR {base}: review revision {commit} interactively or pass --aur-pin {base}={commit}"));
            }
            let binary = std::env::current_exe().map_err(|error| error.to_string())?;
            let mode = if crate::style::enabled() {
                "--review-color"
            } else {
                "--review"
            };
            err.flush().map_err(|error| error.to_string())?;
            let status = gsa_model::privilege::build_command(&binary)
                .args(["--diff-external-recipe", base, commit, mode])
                .stdout(std::process::Stdio::from(std::io::stderr()))
                .status()
                .map_err(|error| error.to_string())?;
            if !status.success() {
                return Err(format!("AUR {base}: review failed ({status})"));
            }
            writeln!(
                err,
                "\n{}",
                legacy(Line::Step, "gsa: ", format!("{base} at {commit}"))
            )
            .map_err(|error| error.to_string())?;
            if !crate::prompt::confirm(
                err,
                &mut std::io::stdin().lock(),
                "Approve this AUR recipe revision?",
            )
            .map_err(|error| error.to_string())?
            {
                return Err(format!("AUR {base}: revision {commit} was declined"));
            }
            checked(gsa_model::privilege::build_command(&binary).args([
                "--approve-external-recipe",
                base,
                commit,
            ]))?;
            approved_pins.insert(base.to_owned(), commit.to_owned());
        }
        inv.aur_pins.extend(approved_pins);
        Ok(())
    }
}
