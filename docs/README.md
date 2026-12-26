# GSA user guide

GSA builds Arch Linux packages from source and installs them in dependency
order. It can also build archives for later use, inspect installed packages
and help you recover a partially completed build.

- [Installation and first run](installation.md) walks through bootstrapping
  the packaged engine and planning your first build.
- [Command-line guide](cli.md) covers selection, packages and archives,
  upgrades, maintenance and scripting.
- [Configuration](configuration.md) explains paths, recipe sources,
  compiler settings and build parallelism.
- [Troubleshooting](troubleshooting.md) shows how to diagnose a refusal,
  find logs and resume a run.
- [Security](../SECURITY.md) explains recipe trust and privilege boundaries.

For engine development, see [Contributing](../CONTRIBUTING.md), the
[architecture](design/architecture.md) and the
[engine contract](design/gsa-contract.md).
