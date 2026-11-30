//! Compare a legacy recipe store with a candidate distributed store.
use std::collections::BTreeSet;
use std::path::Path;

fn edges(topology: &gsa_topo::Topology) -> BTreeSet<String> {
    topology
        .records
        .iter()
        .flat_map(|record| {
            record
                .edges
                .iter()
                .map(|edge| format!("edge {} -> {edge}", record.id))
        })
        .collect()
}

fn batches(topology: &gsa_topo::Topology) -> Result<BTreeSet<String>, gsa_graph::CycleError> {
    let graph = gsa_graph::Graph::build(&topology.records)?;
    let mut rows = BTreeSet::new();
    for batch in graph.coupled_batches() {
        rows.insert(format!("ABI anchor {}", batch.anchor));
        for member in batch.members {
            rows.insert(format!(
                "ABI {} -> {} {:?}",
                batch.anchor, member.id, member.severity
            ));
        }
    }
    Ok(rows)
}

fn diff(before: &BTreeSet<String>, after: &BTreeSet<String>) {
    for row in before.difference(after) {
        println!("- {row}");
    }
    for row in after.difference(before) {
        println!("+ {row}");
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [before, after] = args.as_slice() else {
        return Err("usage: topology-report LEGACY_STORE DISTRIBUTED_STORE".into());
    };
    let before = gsa_topo::load_project(Path::new(before))?;
    let after = gsa_topo::inspect_distributed(Path::new(after))?;
    for decision in &after.decisions {
        println!("provider {decision}");
    }
    if !after.blockers.is_empty() {
        eprintln!("Provisional edge diff. ABI comparison requires a resolvable graph.");
        for blocker in &after.blockers {
            eprintln!("{blocker}");
        }
    }
    diff(&edges(&before.topology), &edges(&after.topology));
    if !after.blockers.is_empty() {
        return Err("resolve the reported blockers before cutover".into());
    }
    diff(&batches(&before.topology)?, &batches(&after.topology)?);
    Ok(())
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("topology-report: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
