<p align="center"><img src="./banner.svg" alt="gentoo-style-arch banner" width="100%"></p>

# Gentoo_Style_Arch — the engine

`gsa`, the build engine for a curated Arch Linux package set. The set itself —
`PKGBUILD` recipes and the declarative topology that orders them — lives in its
own repository,
[ZhangDM-520/gsa-recipe](https://github.com/ZhangDM-520/gsa-recipe).

The engine exists so a large, dependency-coupled desktop and toolchain stack
rebuilds from recipes with one command: it resolves the build order from the
recipe repository's topology, builds and installs each package before its
consumers compile, and keeps the whole run accountable — plan, outcome, and
continuation — as one run record. Nothing here is tuned to a machine; the
recipes are. This repository is ordinary Rust source, and a clean checkout
builds with `cargo`.

## What is here

- **`crates/`** — the workspace (thirteen crates, one binary): the model and the
  `format: 2` run record, the strict topology and recipe loaders, the consumer
  graph and coupled batches, the lane supervisor, makepkg orchestration, the
  install decision seam, fetch-ahead, the side-car state database, the
  report-only QA lints, the `-M` surface and the CLI grammar.
- **`tests/`** — the fixture battery. Fixtures synthesize `$TMPDIR`
  workspaces and PATH stubs; the real-recipe-tree checks read the recipe
  repository through `GSA_RECIPE_CHECKOUT` and skip loudly when it is absent.
  `tests/assets/` is the frozen fish-era engine kept as differential oracle
  material — reference, never a command.
- **`tools/`** — the ABI pre-transaction checker and its hook, installed by the
  `gsa-pm` package.
- **`docs/`** — `gsa-contract.md` (the authoritative interface),
  `build-guide.md`, `architecture.md` and `portability.md`. The design
  records, the ADRs and the fixture inventory are archived in git history;
  the action history lives in the maintainer's private warehouse.

What is deliberately absent: recipes, upstream source trees, package archives,
signatures and build output. The engine consumes a recipe workspace and never
carries one.

## Quickstart

Development on Arch requires Rust 1.101 or newer. Arch's `rust` package
provides both rustc and Cargo. The workspace uses edition 2024.

```sh
cargo build --release      # ./target/release/gsa
cargo test --workspace     # the crate suite
bash tests/run-all.sh      # the fixture battery
```

`tests/run-all.sh` defaults to the **installed** `/usr/bin/gsa` (the contract's
smoke-the-shipped-binary rule) and prints the binary and its owning package;
`GSA_TEST_GSA_BIN=$PWD/target/release/gsa` is the explicit pre-install
override and is reported as a deviation.

Run from outside a development workspace to use the published catalog:

```sh
gsa --help                 # the authoritative command roster
gsa -Sl @git               # the set, in build order
gsa -S --dry-run @git      # plan and decision rows, no mutation
```

Installing it as `/usr/bin/gsa` uses the `gsa-pm` recipe in the recipe
repository — a bootstrap recipe, so a broken engine is always recoverable with
plain `makepkg`:

```sh
# From a reviewed recipe source tree
cd ~/Projects/gsa-recipe
GIT_CONFIG_COUNT=0 makepkg -f --dir packages/gsa-pm
sudo pacman -U packages/gsa-pm/gsa-pm-*.pkg.tar.zst
```

## The two repositories

| Repository | Holds | Memory |
| --- | --- | --- |
| `gentoo-style-arch` (this one) | `crates/`, `tests/`, `tools/`, engine docs | `AGENTS.md`; the history lives in the maintainer's private warehouse |
| `gsa-recipe` | `packages/`, `config/`, `lib/`, recipe fixtures and docs | its own `AGENTS.md`; the history lives in the maintainer's private warehouse |

The engine caches the manifest and fetches recipe bundles on demand. Source
priority is GSA, official Arch, then AUR. Review each new AUR revision before
use. A developer can select a flat workspace through `project` or the current
directory. `-Sy` refreshes only pacman databases. `-Syu` upgrades stock packages
and checks managed outputs for rebuilds.

## Where to go next

| Document | What it answers |
| --- | --- |
| `docs/gsa-contract.md` | **Authoritative.** Grammar, selection, hidden seams, decision rows, exit codes, state layout, concurrency |
| `docs/build-guide.md` | Operations: families, inspect/dry-run/build, installation semantics, environment surface, troubleshooting |
| `docs/architecture.md` | The crate split and the scheduler's invariants |
| `docs/portability.md` | Intensity profiles and their formulas, CPU/ISA policy |
| `AGENTS.md` | The agent-facing README: mental model, how to work here, the rule and pitfall index, where memory lives |
| `CONTRIBUTING.md` | Change hygiene, the validation standard, the commit policy |
| `SECURITY.md` | Trust model and safe-operation rules |

## Licensing

`LICENSE` covers the engine and project documentation only. The recipe set
carries upstream material under its own copyright, license and source terms.
