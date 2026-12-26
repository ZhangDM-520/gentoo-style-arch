<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/banner.svg">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/banner-light.svg">
  <img src="docs/assets/banner.svg" alt="The Package Manager - GSA. Recipe planning, makepkg builds with pacman installs, and run history." width="100%">
</picture>

# The Package Manager - GSA

`gsa` builds and installs a curated set of Arch Linux packages. It reads
the recipe set's build order, builds with makepkg, and installs each
package with pacman before its consumers compile. It records the plan,
outcome, and continuation for each build run.

This repository contains the Rust engine. The [recipe repository](https://github.com/ZhangDM-520/gsa-recipe)
contains the PKGBUILDs and topology, including the `gsa-pm` recipe that
installs the engine, its configuration, shell completions, and pacman hook.

## Getting started

Follow the [installation guide](docs/installation.md) to bootstrap
`gsa-pm` with makepkg. With GSA installed, run these from outside a
development checkout to use the published catalog.

```sh
gsa --help
gsa -Sl @git
gsa -S --dry-run @git
```

The listing shows the selection in build order. The dry run shows the
plan and the available install decisions. See the [user guide](docs/README.md)
for command examples, configuration, and help recovering a failed run.

## Engine development

The workspace uses Rust edition 2024 and requires Rust 1.101 or newer.
From the repository root, build the binary with `cargo build --release`
and run `./target/release/gsa --help`.

- [Scope](SCOPE.md) explains where to report engine and recipe issues.
- [Contributing](CONTRIBUTING.md) covers changes, validation, and commit policy.
- [Crate map](crates/README.md) describes where implementation responsibilities live.
- [Design docs](docs/design/README.md) include the authoritative [engine contract](docs/design/gsa-contract.md).
- [Security](SECURITY.md) describes recipe trust, privilege, and private reporting.
- [Code of conduct](CODE_OF_CONDUCT.md) applies to project participation.

## License

The [MIT license](LICENSE) covers the engine and its documentation.
Recipes and their upstream materials have their own license and source terms.
