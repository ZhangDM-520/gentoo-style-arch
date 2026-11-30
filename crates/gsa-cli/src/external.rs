//! Official Arch and AUR package selection and source dependency closure.

mod checkout;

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
use gsa_recipe::parse_srcinfo_sections;
use gsa_recipe::sync::vercmp;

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

fn aur(kind: &str, name: &str) -> Result<Vec<AurPackage>, String> {
    #[derive(Deserialize)]
    struct Response {
        #[serde(default)]
        results: Vec<AurPackage>,
        error: Option<String>,
    }
    let mut curl = gsa_model::privilege::build_command("curl");
    curl.args([
        "--fail",
        "--silent",
        "--show-error",
        "--max-time",
        "30",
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
    fields
        .get("arch")
        .or_else(|| base.get("arch"))
        .is_some_and(|values| {
            values
                .iter()
                .any(|arch| matches!(*arch, "any") || *arch == std::env::consts::ARCH)
        })
}

fn package_fields(
    fields: &gsa_recipe::SrcinfoFields<'_>,
    base: &gsa_recipe::SrcinfoFields<'_>,
    key: &str,
) -> Vec<String> {
    [key.to_owned(), format!("{key}_{}", std::env::consts::ARCH)]
        .into_iter()
        .flat_map(|key| fields.get(key.as_str()).or_else(|| base.get(key.as_str())))
        .flatten()
        .filter(|value| !value.is_empty())
        .map(|value| (*value).to_owned())
        .collect()
}

#[derive(Default)]
pub(crate) struct ExternalPlan {
    pub recipes: BTreeMap<String, Resolved>,
    edges: BTreeMap<String, BTreeSet<String>>,
    bindings: BTreeMap<String, BTreeMap<String, String>>,
    pub outputs: BTreeMap<String, BTreeSet<String>>,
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
        self.recipes.contains_key(id)
            || self.edges.contains_key(id)
            || self.bindings.contains_key(id)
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
        let wire = rows
            .iter()
            .map(TopologyRecord::wire)
            .collect::<Vec<_>>()
            .join("\n");
        project.topology =
            gsa_topo::parse_topology(&wire, "resolved recipes", &gsa_topo::ConstProbe(true))
                .map_err(|error| error.to_string())?;
        Graph::build(&project.topology.records).map_err(|error| error.to_string())?;
        Ok(())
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

    pub fn describe(&self, selection: &Selection, err: &mut dyn Write) {
        for (_, id) in &selection.listed {
            if let Some(recipe) = self.recipes.get(id.as_str()) {
                let _ = writeln!(
                    err,
                    "gsa: recipe {id} {} {} {}",
                    recipe.checkout.source.name(),
                    recipe.checkout.base,
                    recipe.checkout.commit
                );
                for (requirement, provider) in self.bindings.get(id.as_str()).into_iter().flatten()
                {
                    let _ = writeln!(err, "gsa: recipe dependency {id} {requirement} {provider}");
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
    stock: Vec<Stock>,
    installed: LocalDb,
    plan: ExternalPlan,
    explicit: BTreeSet<String>,
}

impl Resolver<'_> {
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

    fn gsa_provider(&self, requirement: &Requirement<'_>) -> Result<Option<Provider>, String> {
        let mut exact = BTreeMap::new();
        let mut provides = BTreeMap::new();
        for row in self.gsa.graph.records() {
            let Some(meta) = self.gsa.db.get(row.id.as_str()) else {
                continue;
            };
            let version = meta.srcinfo.as_ref().and_then(|info| info.full_version());
            let names = meta.pkgnames();
            if names.iter().any(|name| name == requirement.name)
                && requirement.matches(requirement.name, version.as_deref())?
            {
                exact.insert(row.id.to_string(), requirement.name.to_owned());
            }
            let Some(srcinfo) = self.gsa_srcinfo(row.id.as_str())? else {
                continue;
            };
            let sections =
                parse_srcinfo_sections(&srcinfo, &row.path).map_err(|error| error.to_string())?;
            for (name, fields) in &sections.outputs {
                if supports_arch(fields, &sections.base)
                    && requirement.provided_by(&package_fields(
                        fields,
                        &sections.base,
                        "provides",
                    ))?
                {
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
            return Ok(catalog.source_metadata(id).map(|(srcinfo, _)| srcinfo));
        }
        let Some(row) = self.gsa.project.topology.get(id) else {
            return Ok(None);
        };
        let path = self.gsa.project.root.join(&row.path).join(".SRCINFO");
        gsa_model::read::optional(&path).map_err(|error| format!("{}: {error}", path.display()))
    }

    fn external(&mut self, requirement: &Requirement<'_>) -> Result<Provider, String> {
        for pkg in &self.stock {
            if requirement.matches(&pkg.name, Some(&pkg.version))? {
                let (base, version, name) =
                    (pkg.base.clone(), pkg.version.clone(), pkg.name.clone());
                return self.fetch(Source::Official, &base, Some(&version), &name, requirement);
            }
        }
        let mut official = BTreeMap::new();
        for pkg in &self.stock {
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
        for pkg in aur("info", requirement.name)? {
            if requirement.matches(&pkg.name, Some(&pkg.version))? {
                return self.fetch(Source::Aur, &pkg.package_base, None, &pkg.name, requirement);
            }
        }
        let mut candidates = BTreeMap::new();
        for candidate in aur("search", requirement.name)? {
            for pkg in aur("info", &candidate.name)? {
                if requirement.provided_by(&pkg.provides)? {
                    candidates.insert(pkg.package_base, pkg.name);
                }
            }
        }
        let base = self
            .unique(requirement.name, candidates.keys().cloned().collect())?
            .ok_or_else(|| format!("no recipe satisfies {}", requirement.name))?;
        self.fetch(Source::Aur, &base, None, &candidates[&base], requirement)
    }

    fn fetch(
        &mut self,
        source: Source,
        base: &str,
        version: Option<&str>,
        output: &str,
        requirement: &Requirement<'_>,
    ) -> Result<Provider, String> {
        if self.gsa.graph.index_of(base).is_some() {
            return Err(format!(
                "external package base {base} collides with a GSA recipe ID"
            ));
        }
        if !self.plan.recipes.contains_key(base) {
            let recipe = resolve_for_build(source, base, version)
                .map_err(|error| format!("{} {base}: {error}", source.name()))?;
            self.plan.recipes.insert(base.to_owned(), recipe);
        }
        let recipe = &self.plan.recipes[base];
        if recipe.checkout.source != source {
            return Err(format!(
                "{base}: selected from both {} and {}",
                recipe.checkout.source.name(),
                source.name()
            ));
        }
        let sections =
            parse_srcinfo_sections(&recipe.srcinfo, base).map_err(|error| error.to_string())?;
        let package = sections
            .outputs
            .iter()
            .find(|(name, fields)| *name == output && supports_arch(fields, &sections.base));
        if sections
            .base
            .get("pkgbase")
            .and_then(|v| v.first())
            .copied()
            != Some(base)
        {
            return Err(format!(
                "{base}: recipe metadata has a different package base"
            ));
        }
        let (_, fields) = package.ok_or_else(|| {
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
            ));
        }
        if let Some(version) = version {
            if vercmp(&actual, version) != Some(0) {
                return Err(format!(
                    "{base}: official recipe version {actual} differs from sync version {version}"
                ));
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

    fn requirements(&mut self, id: &str) -> Result<(), String> {
        let external = self.plan.recipes.get(id);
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
            let checks = self
                .catalog
                .and_then(|catalog| catalog.source_metadata(id))
                .is_some_and(|(_, checks)| checks);
            // Honor GSA's authored topology edges when resolving the recipe's dependency graph.
            self.plan.edges.entry(id.to_owned()).or_default().extend(
                row.edges
                    .iter()
                    .filter(|dep| {
                        self.gsa.db.get(dep.as_str()).is_some_and(|meta| {
                            meta.pkgnames()
                                .iter()
                                .all(|name| self.installed.get(name).is_none())
                        })
                    })
                    .map(ToString::to_string),
            );
            (local_srcinfo.as_str(), checks)
        };
        let sections = parse_srcinfo_sections(srcinfo, id).map_err(|error| error.to_string())?;
        let mut required = BTreeSet::new();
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
            for field in ["depends", "makedepends", "checkdepends"] {
                if field == "checkdepends" && !check {
                    continue;
                }
                required.extend(package_fields(fields, &sections.base, field));
            }
        }
        if own.is_empty() {
            return Err(format!("{id}: no outputs for {}", std::env::consts::ARCH));
        }
        for raw in required {
            let requirement = Requirement::parse(&raw).map_err(|error| format!("{id}: {error}"))?;
            let mut own_provider = None;
            for (output, capabilities) in &own {
                if requirement.provided_by(capabilities)? {
                    own_provider = Some(output.clone());
                    break;
                }
            }
            if let Some(output) = own_provider {
                if let Some(outputs) = self.plan.outputs.get_mut(id) {
                    outputs.insert(output.clone());
                }
                self.plan
                    .bindings
                    .entry(id.to_owned())
                    .or_default()
                    .insert(raw, output);
                continue;
            }
            let mut installed = None;
            for pkg in self.installed.packages() {
                if requirement.matches(&pkg.name, Some(&pkg.version))?
                    || requirement.provided_by(&pkg.provides)?
                {
                    installed = Some(pkg.name.clone());
                    break;
                }
            }
            if let Some(installed) = installed {
                self.plan
                    .bindings
                    .entry(id.to_owned())
                    .or_default()
                    .insert(raw, installed);
                continue;
            }
            let provider = match self.gsa_provider(&requirement)? {
                Some(provider) => provider,
                None => self
                    .external(&requirement)
                    .map_err(|error| format!("{id}: {raw}: {error}"))?,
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

pub(crate) fn can_start_without_store(inv: &Invocation) -> bool {
    !inv.targets.is_empty()
        && inv
            .targets
            .iter()
            .all(|target| crate::catalog::valid_id(target))
}

pub(crate) fn empty_project() -> gsa_topo::ProjectConfig {
    gsa_topo::ProjectConfig {
        root: PathBuf::new(),
        topology: Default::default(),
        defaults: Default::default(),
        abi_exclusions: Vec::new(),
        sets: Vec::new(),
    }
}

fn missing_targets(ctx: &Ctx<'_>, inv: &Invocation) -> Vec<(usize, String)> {
    inv.targets
        .iter()
        .enumerate()
        .filter(|(_, target)| {
            !target.starts_with('@')
                && crate::catalog::valid_id(target)
                && select::resolve_ref(ctx, target, 0).is_err()
                && ctx.db.by_pkgname(target).is_none()
        })
        .map(|(idx, target)| (idx, target.clone()))
        .collect()
}

pub(crate) fn has_missing_targets(ctx: &Ctx<'_>, inv: &Invocation) -> bool {
    !missing_targets(ctx, inv).is_empty()
}

pub(crate) fn plan_project(
    project: &gsa_topo::ProjectConfig,
    root: &Path,
    catalog: Option<&crate::catalog::Catalog>,
    user_sets: &[(String, Vec<String>)],
    inv: &mut Invocation,
) -> Result<ExternalPlan, String> {
    let graph = Graph::build(&project.topology.records).map_err(|error| error.to_string())?;
    let db = ExternalPlan::default().recipe_db(root, &graph, catalog)?;
    plan(
        &Ctx {
            project,
            graph: &graph,
            db: &db,
            user_sets: user_sets.to_vec(),
        },
        inv,
        catalog,
    )
}

fn plan(
    ctx: &Ctx<'_>,
    inv: &mut Invocation,
    catalog: Option<&crate::catalog::Catalog>,
) -> Result<ExternalPlan, String> {
    let missing = missing_targets(ctx, inv);
    if missing.is_empty() {
        return Ok(ExternalPlan::default());
    }
    let conf = inv.config.as_deref().map(Path::new);
    let root = gsa_install::pacman_db_root_for(conf)?;
    let installed = LocalDb::load(&root)?;
    if let Some(error) = crate::world::completeness_error(&installed) {
        return Err(error);
    }
    let mut resolver = Resolver {
        gsa: ctx,
        catalog,
        stock: official(conf, &root)?,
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
    inv.external_targets = inv.targets.clone();
    for (index, target) in missing {
        let requirement = Requirement::parse(&target)?;
        inv.targets[index] = match resolver.gsa_provider(&requirement)? {
            Some(provider) => provider.recipe,
            None => resolver.external(&requirement)?.recipe,
        };
        resolver.explicit.insert(inv.targets[index].clone());
    }
    let mut walked = BTreeSet::new();
    loop {
        let next = resolver
            .plan
            .recipes
            .keys()
            .chain(resolver.plan.edges.values().flatten())
            .find(|id| !walked.contains(*id))
            .cloned();
        let Some(id) = next else { break };
        resolver.requirements(&id)?;
        walked.insert(id);
    }
    Ok(resolver.plan)
}

impl ExternalPlan {
    pub fn authorize(
        &self,
        selection: &Selection,
        inv: &Invocation,
        err: &mut dyn Write,
    ) -> Result<(), String> {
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
                continue;
            }
            if !crate::prompt::interactive(inv.machine_requested()) {
                return Err(format!("AUR {base}: review revision {commit} interactively or pass --aur-pin {base}={commit}"));
            }
            let binary = std::env::current_exe().map_err(|error| error.to_string())?;
            let diff = checked(gsa_model::privilege::build_command(&binary).args([
                "--diff-external-recipe",
                base,
                commit,
            ]))?;
            writeln!(err, "gsa: review AUR {base} at {commit}")
                .map_err(|error| error.to_string())?;
            err.write_all(&diff.stdout)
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
        }
        Ok(())
    }
}
