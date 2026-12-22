//! The installed world, as the two expansion seams read it: consumer
//! expansion in `select` and the ABI rebuild wave in `gsa-abi`.
//!
//! Managed selection joins only reconciled recipe owners. ABI checks retain
//! a view of live package names, including stock packages.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use gsa_graph::Graph;
use gsa_install::localdb::{LocalCensus, LocalDb};
use gsa_recipe::RecipeDb;

use crate::args::Invocation;

/// Every output name one recipe can be installed under: its id (`pkgbase`
/// fallback), the committed `.SRCINFO` pkgbase, and its declared pkgnames.
/// The prerequisite seam and the expansion filter share this one set, so a
/// split output installed under a pkgname is never read as absent.
pub(crate) fn output_names(db: &RecipeDb, record: &gsa_model::TopologyRecord) -> Vec<String> {
    let mut names = vec![record.id.as_str().to_string()];
    if let Some(meta) = db.get(record.id.as_str()) {
        if let Some(info) = &meta.srcinfo {
            if let Some(base) = &info.pkgbase {
                names.push(base.clone());
            }
        }
        names.extend(meta.pkgnames());
    }
    names.sort();
    names.dedup();
    names
}

/// The unreadable-entry refusal for a seam that DECIDES on the world: a
/// consumer could be hidden in the part that could not be read, and
/// dropping it would build past a real consumer (rule 71 — unreadable is
/// never absent).
pub(crate) fn completeness_error(local: &LocalDb) -> Option<String> {
    let first = local.unreadable.first()?;
    Some(format!(
        "the installed DB has {} unreadable entr{} ({first}) — the installed world is unknown, and no consumer may be dropped from expansion on a partial read",
        local.unreadable.len(),
        if local.unreadable.len() == 1 { "y" } else { "ies" },
    ))
}

/// The recipe ids with at least one installed output. Parsed once per verb;
/// every seam in that verb reads this one answer.
pub(crate) struct InstalledWorld {
    recipes: BTreeSet<String>,
    managed_recipes: BTreeSet<String>,
}

impl InstalledWorld {
    /// The world a work verb decides on. `Err` when the DB cannot be read
    /// or has unreadable entries (UNKNOWN world state, never an empty one).
    pub(crate) fn load(
        inv: &Invocation,
        graph: &Graph<'_>,
        db: &RecipeDb,
    ) -> Result<(Self, LocalCensus), String> {
        let (db_root, local) = Self::load_local(inv)?;
        let world = Self::from_local(inv, graph, db, &db_root, local.descriptors())?;
        Ok((world, local))
    }

    pub(crate) fn load_local(inv: &Invocation) -> Result<(PathBuf, LocalCensus), String> {
        let conf = inv.config.as_deref().map(Path::new);
        let db_root = gsa_install::localdb::pacman_db_root_for(conf)?;
        let local = LocalCensus::load(&db_root)?;
        if let Some(message) = completeness_error(local.descriptors()) {
            return Err(message);
        }
        Ok((db_root, local))
    }

    pub(crate) fn from_local(
        inv: &Invocation,
        graph: &Graph<'_>,
        db: &RecipeDb,
        db_root: &Path,
        local: &LocalDb,
    ) -> Result<Self, String> {
        let mut world = Self::from_db(graph, db, local);
        let state = gsa_model::config::resolve_state_dir(inv.state_dir.as_deref())?;
        let owners = gsa_install::managed::current_from_db(&state, db_root, local)?;
        world.managed_recipes = owners.into_iter().map(|owner| owner.recipe).collect();
        Ok(world)
    }

    /// The derivation both seams share, for a caller that already parsed the
    /// DB (the update path's stale set, the install path's swap plan).
    pub(crate) fn from_db(graph: &Graph<'_>, db: &RecipeDb, local: &LocalDb) -> Self {
        let recipes = graph
            .records()
            .iter()
            .filter(|record| {
                output_names(db, record)
                    .iter()
                    .any(|name| local.get(name).is_some())
            })
            .map(|record| record.id.as_str().to_string())
            .collect();
        Self {
            recipes,
            managed_recipes: BTreeSet::new(),
        }
    }

    /// Inferred edges can introduce extra ABI participants after selection.
    /// Keep the ownership snapshot that determined consumer membership.
    pub(crate) fn with_final_graph(
        self,
        graph: &Graph<'_>,
        db: &RecipeDb,
        local: &LocalDb,
    ) -> Self {
        Self {
            managed_recipes: self.managed_recipes,
            ..Self::from_db(graph, db, local)
        }
    }

    pub(crate) fn contains(&self, recipe_id: &str) -> bool {
        self.managed_recipes.contains(recipe_id)
    }

    /// The recipe-id view the ABI planner takes: its seeds and closure name
    /// topology ids, never pacman pkgnames.
    pub(crate) fn recipe_ids(&self) -> &BTreeSet<String> {
        &self.recipes
    }
}
