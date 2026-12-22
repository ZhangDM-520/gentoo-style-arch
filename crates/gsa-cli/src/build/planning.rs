//! Startup decisions shared by the plan and the live build.

use super::{extend_selection, wave_check, WaveGate, WaveStateError};
use crate::args::Invocation;
use crate::exit::{Exit, RefusalClass};
use crate::external::ExternalPlan;
use crate::output::{legacy, line as output_line, Line};
use crate::select::{self, Ctx, Selection, SelectionDraft};
use gsa_install::{LocalDb, WithArchive};
use std::io::Write;
use std::path::{Path, PathBuf};

pub(super) enum Mode {
    Plan,
    Live,
}

pub(super) struct Planning {
    pub selection: Selection,
    pub expansion_basis: usize,
    pub state_dir: PathBuf,
    pub result: Result<Vec<WithArchive>, RefusalClass>,
    pub installed: Option<gsa_install::localdb::LocalCensus>,
}

pub(super) fn assess(
    ctx: &Ctx<'_>,
    draft: Option<SelectionDraft>,
    inv: &mut Invocation,
    external: &mut ExternalPlan,
    mode: Mode,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<Planning, Exit> {
    // Resolve usage before returning a refusal on unknown installed state.
    // A live invocation has already passed its privilege gate here.
    let draft = match (draft, &external.catalog_selection) {
        (Some(draft), _) => Some(draft),
        (None, Some(_)) => None,
        (None, None) => Some(
            select::resolve_selection(ctx, &inv.targets, &inv.ranges, inv.leaf)
                .map_err(|error| error.into_exit())?,
        ),
    };
    let evidence = if inv.leaf {
        Ok(None)
    } else {
        external.installed_world(inv, ctx.graph, ctx.db).map(Some)
    };
    let world = evidence
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        .map(|(world, _)| world);
    let mut selection = match &external.catalog_selection {
        Some(selection) => selection.clone(),
        None => draft
            .expect("selection without a precomputed catalog selection has a draft")
            .finish_for_build(
                ctx,
                err,
                crate::prompt::interactive(inv.machine_requested()),
                world,
            )
            .map_err(|error| error.into_exit())?,
    };
    if matches!(mode, Mode::Plan) {
        crate::write_notes(err, &selection.notes);
    }
    let expansion_basis = selection.listed.len();
    crate::builddir::resolve(inv, err)?;
    let state_dir =
        gsa_model::config::resolve_state_dir(inv.state_dir.as_deref()).map_err(Exit::Usage)?;

    let result: Result<_, String> = (|| {
        let installed = evidence
            .as_ref()
            .map_err(Clone::clone)?
            .as_ref()
            .map(|(_, db)| db);
        let members = crate::stock::lookup(inv.config.as_deref(), &inv.with)?;
        let archives = match mode {
            Mode::Plan => {
                for line in members.describe() {
                    let _ = writeln!(err, "{}", output_line(Line::Note, format!("with {line}")));
                }
                Vec::new()
            }
            Mode::Live => {
                crate::stock::materialize_and_announce(members, inv.config.as_deref(), err)?
            }
        };
        let empty = LocalDb::default();
        crate::prepare::apply_missing_prerequisites(
            &mut selection,
            ctx,
            installed.map_or(&empty, |db| db.descriptors()),
            inv,
            err,
        )?;
        external.add_prerequisites(&mut selection, ctx.graph);
        let recipe_of_name = crate::install::workspace_recipe_of_name(ctx.db);
        let wave = wave_check(
            out,
            err,
            ctx.graph,
            &selection,
            &WaveGate {
                state_dir: &state_dir,
                conf: inv.config.as_deref().map(Path::new),
                recipe_of_name: &recipe_of_name,
                world,
                installed,
            },
        )
        .map_err(|WaveStateError(message)| message)?;
        extend_selection(&mut selection, &wave.additions);
        Ok((archives, wave.uncovered))
    })();

    let result = match result {
        Ok((_, true)) => Err(RefusalClass::AbiConsumerUncovered),
        Ok((archives, false)) => Ok(archives),
        Err(message) => {
            let _ = writeln!(err, "{}", legacy(Line::Error, "gsa: ", message));
            Err(RefusalClass::StartupRefused)
        }
    };
    Ok(Planning {
        selection,
        expansion_basis,
        state_dir,
        result,
        installed: evidence.ok().flatten().map(|(_, db)| db),
    })
}
