# The `gsa` Rust workspace

The workspace builds one binary, `gsa`. Use the
[architecture guide](../docs/design/architecture.md) for dependency boundaries
and scheduler invariants, and the [engine contract](../docs/design/gsa-contract.md)
for the CLI, install decisions, and record formats.

| Crate | Responsibility |
| --- | --- |
| `gsa-model` | Shared domain types, configuration resolution, build layout, and the run record |
| `gsa-topo` | Recipe-local topology, build defaults, and user-set loading |
| `gsa-recipe` | Recipe metadata, source classification, version evidence, source preparation, and toolchain identity |
| `gsa-graph` | Selection expansion, canonical build order, and coupled batches |
| `gsa-abi` | Installed ELF view, ABI subscriptions, rebuild waves, and compatibility checks |
| `gsa-sched` | Lane supervision, resource budgets, dispatch, and signal handling |
| `gsa-build` | makepkg invocation, lane workspaces, and build cache operations |
| `gsa-install` | Install decision rows, pacman transactions, and IgnorePkg registration |
| `gsa-fetch` | Source verification and fetch-ahead |
| `gsa-state` | Package archive index, run history, and other engine state |
| `gsa-qa` | QA check registry and finding types |
| `gsa-maint` | Maintenance, audit, doctor, and repair operations |
| `gsa-cli` | Binary entry point, argument parsing, command orchestration, completion, and terminal output |

From the repository root, use `cargo build --release` and
`./target/release/gsa --help`. See [Contributing](../CONTRIBUTING.md#validation)
for the local validation commands and fixture requirements.
