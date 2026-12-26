# Project scope

This repository owns `gsa`, the Arch Linux engine that resolves a recipe
selection, coordinates makepkg workers and pacman transactions, and records
build and install outcomes.

| Area | Owner |
| --- | --- |
| CLI, completion, config resolution, and diagnostics | This repository |
| Topology loading, selection, scheduling, build and install safety policies | This repository |
| Engine state, maintenance commands, integration fixtures, and pacman hook implementation | This repository |
| PKGBUILDs, recipe-local manifests, patches, and defaults or exclusions shipped with the catalog | [`gsa-recipe`](https://github.com/ZhangDM-520/gsa-recipe) |
| `gsa-pm` packaging, installed file placement, and recipe publication | [`gsa-recipe`](https://github.com/ZhangDM-520/gsa-recipe) |
| General Arch administration, other Linux distributions, and upstream package defects | The relevant distribution or upstream project |

A malformed topology entry belongs with the recipe set. Rejecting a valid
entry, resolving the wrong build order, or giving an unusable diagnosis
belongs with the engine. File regular reports in the owning repository.
Use the private route in [Security](SECURITY.md) for sensitive reports.

See [Contributing](CONTRIBUTING.md) for engine changes and the
[engine contract](docs/design/gsa-contract.md) for supported behavior.
