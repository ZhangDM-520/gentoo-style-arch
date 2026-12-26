# Troubleshooting

## Start with the reason and saved record

Keep the first diagnostic and the final summary. A package marked
`parked` may be waiting on an earlier package. Find that earlier
package's reason before debugging the downstream build itself.

```sh
gsa -Ml --tail recipe-id
gsa -Mh
gsa -Mh --show run-id
```

Substitute the recipe and run ID shown by GSA. Use the original
`--state-dir` when you set a custom state location. For a fresh capture,
`--machine` includes the full run record. The package log is useful
when the engine got far enough to launch a lane. An early refusal can
instead be explained entirely in terminal output and the run record.

| Exit code | Meaning |
| --- | --- |
| 0 | The selected work succeeded, including valid skips. |
| 1 | A build failed with `--fail-fast`; dispatch stopped. |
| 2 | Invalid usage, input or selection. |
| 3 | The run refused to start or reached a safety gate. |
| 4 | A build failed; unrelated work could continue. |
| 5 | Work deferred or parked with no build failure. |
| 130 | The run was interrupted. |

## Before a build starts

- **Empty or unexpected selection.** Run `gsa -Sl` with the same
  targets and ranges. Check which recipe source GSA is using and whether
  the named recipe, split output or set is present. If you moved the
  checkout, check `project` in your configuration.
- **Permission or build user refusal.** Run the write from a regular
  user's shell as `sudo gsa …`. Check access to the displayed cache
  and source paths as that user. The default system state is root-owned.
- **`host-prerequisite-missing` or `toolchain-unavailable`.** Install
  the program or package identified in the diagnostic. If it already
  works in your user shell, check whether sudo's configured PATH
  includes its directory.
- **A run lock or pacman lock is held.** Let the owner finish or
  investigate why it is stuck. Use `gsa -Md` to inspect GSA state
  before any repair. A pacman lock can belong to pacman outside GSA.
  Leave the lock in place while any process holds it.
- **The engine is waiting before the build path question.** Recipe
  source selection and catalog verification can require remote lookups.
  Check the last step, connectivity and available disk space. Set
  `--build-dir` if you want to supply the path up front.

## Source checks and deferrals

| Reason or symptom | What to check |
| --- | --- |
| `upstream-unverified` | Find the named lookup in the diagnostic. Verify network access or the relevant Arch package/version data, then retry. A missing or inconsistent recipe declaration requires a recipe fix. |
| `anchoring-refused` | Check the reported tag, commit and checksum preparation detail. Fix missing upstream evidence or write access to a local recipe or staging directory as appropriate. |
| `source-unfetchable` | Check the reported remote, ref and build user's access to the source cache. Retry once the source is reachable. |
| `mirror-unusable` | Run `gsa -Md` to inspect the mirror. For a missing `refs/` directory, `sudo gsa -Md --fix` can restore the directory. Other damage needs the repair identified in the diagnostic. |
| Catalog or bundle verification fails | Retry after the publisher confirms a valid publication. When intentionally switching to a newer publication, start a new run without the old catalog digest pin. Report a persistent mismatch with the recipe and digests shown. |
| Published checksum mismatch | Report the recipe, source and version to its publisher. Wait for a verified release or recipe correction. |

When your goal is to build the authored version and checksums, a fresh
run with `--no-sync` selects those inputs instead of following live
version updates. It still verifies the declared sources.

## Pacman and ABI diagnostics

- **`need-rebuild <package> <soname>`.** The provider transaction
  warns that an installed consumer will lose the old library. Look at
  the consumer named in the warning and plan its rebuild or upgrade
  against the new provider. Use `gsa -Qr` to inspect installed links.
- **An incoming package needs a missing library.** Resolve the missing
  provider or rebuild the incoming archive against the intended
  libraries. An incoming install can be refused even when the system
  already contains an older working version.
- **GSA names a stock consumer in an ABI refusal.** If the diagnostic
  offers a specific `--with` repair, review the proposed transaction
  with that repository package. This allows the needed archive to join
  the provider's `-S` install transaction and undergo its ABI checks.
- **Dependency installation failed.** Read pacman's error in the
  package log, check package availability and database consistency,
  then retry the run after fixing the dependency issue.

## Resource pressure and recovery

Check free space on both build and source filesystems. If the system
is under pressure, try `--lanes 1 --intensity low`, or supply a smaller
fixed `--jobs` count. For a previous hard freeze or suspected out-of-memory
event, check the kernel journal from that boot if retained. A compiler or
effective configuration change may also require additional space or time
for a clean rebuild. The package log and toolchain cleanup diagnostic
identify which package is affected.

After fixing the original failure, read the saved record's
`remaining:` and `command:` fields. Review the generated command,
including any pinned catalog or official recipe revision and any
`env-required:` settings. A continuation can preserve the original
publication when the required cached or remote data is available.
When you need updated recipes instead, make a fresh plan and rebuild
with the intended inputs.

To reuse an already built archive set when appropriate, choose
`--skip` to check freshness or `--skip-built` to skip upstream
freshness probes. See the [command-line guide](cli.md#build-archives-or-reuse-an-existing-build)
for the difference.

For a report to the project, include the GSA package version, invocation,
first error, reason key, relevant log lines and corresponding run record.
Review them for personal paths, private URLs and credentials before
posting. Report security issues through the
[private reporting route](../SECURITY.md#reporting).
