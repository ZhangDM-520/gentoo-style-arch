# Installation and first run

## Prepare the host

Use an up-to-date Arch-based x86_64 system with a regular user account that
can run sudo. Install the build prerequisites through pacman. Building the
engine requires Rust 1.101 or newer and Cargo.

```sh
sudo pacman -Syu --needed base-devel git curl rust sudo util-linux
rustc --version
```

Allow room for both downloaded sources and compiled trees. If your home
filesystem is short on space, choose a [build and source cache](configuration.md#choose-cache-and-state-paths)
before starting a large build.

## Build and install the package

The engine source lives in this repository. Its bootstrap package,
`gsa-pm`, lives in [gsa-recipe](https://github.com/ZhangDM-520/gsa-recipe).
Clone it as your regular user. Review the recipe and its files before
running makepkg. A PKGBUILD is executable shell code.

```sh
git clone https://github.com/ZhangDM-520/gsa-recipe.git
cd gsa-recipe/packages/gsa-pm
less PKGBUILD
GIT_CONFIG_COUNT=0 makepkg --syncdeps
makepkg --packagelist
```

Install the exact archive made by the build. Use the archive path listed
by makepkg in place of the example path below.

```sh
sudo pacman -U /absolute/path/to/gsa-pm-version-x86_64.pkg.tar.zst
pacman -Q gsa-pm
gsa --help
```

The package installs the command, configuration templates and shell
completions. You can repeat the bootstrap through makepkg to repair an
unusable GSA installation.

## Plan your first build

Leave the recipe checkout to use the published catalog, or intentionally
stay in it to use local recipes. A configured `project` or
`recipe_manifest_url` also affects that choice.

```sh
cd "$HOME"
gsa -Sl @git
gsa -S --dry-run --no-build-dir-prompt @git
```

The listing gives the build order. The plan gives the proposed actions.
For a first install, choose one recipe ID from the listing and preview
just that target. Replace `recipe-id` below with your choice.

```sh
gsa -S --dry-run --no-build-dir-prompt recipe-id
sudo gsa -S recipe-id
```

Run the second command once the proposed actions match your intent.
Your account owns source and build-cache work. GSA and pacman run as root
during the install. At the build-directory prompt, Enter keeps the shown
path, an absolute path or `~/…` changes it for this run, and `q` cancels.

Use `gsa -Qd` after the run to inspect GSA-managed installs and `gsa -Mh`
to find the saved run record.

## Enable shell completion

The package provides Fish, Bash and Zsh wrappers under `/usr/share`.
Open a new shell and try `gsa -Q<TAB>` or `gsa -S @<TAB>`. Bash needs
its completion support loaded and Zsh needs `compinit` in its startup
configuration. With a binary built from source, you can obtain a wrapper
with `gsa --print-completion bash`, replacing `bash` with `fish` or
`zsh` as needed.

Catalog candidates use a local cache that GSA refreshes in the
background. A first Tab with a cold cache can return fewer options.
Installed-package completions use the local pacman database.

Continue with the [command-line guide](cli.md) or see
[troubleshooting](troubleshooting.md) if the first run stops.
