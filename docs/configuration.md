# Configuration

Keep personal settings in `~/.config/gsa/` for the account you use to
run `sudo gsa`. GSA reads system settings from `/etc/gsa/` first, then
applies the build user's settings. This lets you change one setting in
`~/.config/gsa/gsa.conf` and inherit the rest. Paths starting with `~/`
resolve to the build user's home, including under sudo.

`gsa.conf` uses one `key = value` per line, with blank lines and
whole-line comments starting with `#`. A malformed record or unknown
key reports the file and line. `GSA_CONF` selects a single `gsa.conf`.
`GSA_CONF_DIR` selects a single directory for configuration and
per-compiler makepkg files. Set overrides on the invocation that needs
them. For a privileged run, pass a needed variable explicitly under sudo,
subject to your sudo policy.

## Choose cache and state paths

| Purpose | Key | Default |
| --- | --- | --- |
| Temporary build trees, staging and finished archives | `build_dir` | Build user's `~/.cache/gsa` |
| Downloaded sources and VCS mirrors | `srcdest` | Build user's `~/.gsa-src` |
| Logs, run records, indexes and locks | `state_dir` | `/var/lib/gsa` |

For build and state paths, a command-line flag wins over its environment
variable, then the config key, then the default. For sources, set
`srcdest` in `gsa.conf`. GSA passes that resolved path to makepkg.

An example personal file for a user with space under their home directory:

```ini
build_dir = ~/.cache/gsa-build
srcdest = ~/.cache/gsa-sources
```

Archives land under `<build_dir>/pkgs/`, alongside the `build/` and
`pkg/` directories. The build user needs access to the cache and the
source directory. Root ownership of the state directory is expected.
Keep the state directory persistent when you need build logs or run
history after a reboot. Continue using the same state root when resuming
or querying a relocated run.

To override the prompt with a path for one run:

```sh
sudo gsa -S --build-dir "$HOME/.cache/gsa-build" @git
```

`GSA_BUILD_DIR` also provides an explicit answer.
`--no-build-dir-prompt` uses the resolved path without asking.
GSA skips this prompt when stdin is non-interactive. An unattended
runner with an allocated terminal can set `CI=1` to suppress
the build-directory and `@app` prompts. Recipe archive consent can
still require a terminal.

## Choose a recipe source

The published catalog is the default outside a development workspace.
A `project` setting selects a flat local recipe checkout. Without
that setting, running in a flat checkout can select it automatically.
Use a trusted `recipe_manifest_url` to explicitly select an HTTPS
catalog. For example, this sets the standard published URL explicitly:

```ini
recipe_manifest_url = https://raw.githubusercontent.com/ZhangDM-520/gsa-recipe/main/manifest.json
```

Catalog mode refreshes and verifies the manifest. GSA downloads
selected recipe bundles on demand and checks them against the catalog.
The standard catalog also checks Git publication history and source
trees. A custom HTTPS catalog relies on its manifest and archive
declarations. Supply a catalog only when you trust its publisher.

## Tune build parallelism

A *lane* builds one ready recipe. Workers are the makepkg job count
within a lane. Leave `--lanes auto` and `--jobs auto` to let GSA size
concurrency from the available CPU and memory and estimate workers
for each package. Ready lanes share the budget. Successful builds can
inform future assignments through build history. An explicit
`--jobs N` requests a per-lane count subject to the host budget.
GSA reports the value it uses when it clamps the request.

```sh
sudo gsa -S --lanes 1 --intensity low @git
```

| Intensity | Budget share |
| --- | ---: |
| `low` | 35% |
| `medium` | 75% |
| `high` | 95% |
| `xhigh` | 110% |

Shares apply to CPU and to memory after the configured reserve.
`xhigh` can request more resources than the host reports. A lower
intensity leaves more headroom on a desktop. Flag overrides beat
`GSA_LANES`, `GSA_JOBS` and `GSA_INTENSITY`, which beat recipe
planning defaults. The built-in intensity is `medium`.

Set `GSA_BUILD_HISTORY=off` to use baseline estimates or provide an
absolute path to keep a separate history. By default samples for the
build user live under `~/.local/state/gsa/`. Use `gsa -M --export-build-history` as the build user to export those
samples.
See [adaptive worker assignment](design/portability.md#adaptive-worker-assignment)
for the scheduler rules.

## Configure the compiler

Use `--toolchain gcc` or `--toolchain clang` to override the recipe's
compiler-family selection for a run. GSA finds the compiler through
the runtime PATH, which can differ under sudo.

Set `extra_cflags` and `extra_ldflags` in `gsa.conf` to append options.
For broader compiler settings, GSA reads `gcc-makepkg.conf` or
`clang-makepkg.conf` from the same configuration layers. GSA builds its
own makepkg configuration from those layers and its builtin defaults.
Host makepkg configuration applies to standalone makepkg, such as when
bootstrapping `gsa-pm`.

Changing the effective compiler or build configuration can invalidate
cached build trees. GSA checks recorded build identity and cleans stale
artifacts before reuse. For a refusal, inspect the cause and path shown
before editing files or retrying.
