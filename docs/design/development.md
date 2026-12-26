# Engine development

See [Contributing](../../CONTRIBUTING.md) for build requirements, the validation block, and commit conventions. The [crate map](../../crates/README.md) shows where to make changes.

## Find the owning code

- Start at `gsa-cli` for argument parsing, selection, terminal output, and exit rendering. Inspect `gsa --help` for supported spellings and environment inputs.
- Use the shared config resolver, build layout, build-user command constructor, and required or optional file readers in `gsa-model`. Keep an unreadable input distinct from an absent one.
- Update install policy through the typed decision seam in `gsa-install`. Keep all install callers on the same gate and executor.
- Trace dispatch and resource reservations in `gsa-sched`. Derive progress views from its existing `Progress` fold, and use the typed run record for machine output and history.

## Verify the affected interface

- Check decisions and outcomes through the existing seams and record rows. See the [contract's hidden seams](gsa-contract.md#d-hidden-test-seams-and-stub-conventions) for fixture entry points and the [change-control rules](gsa-contract.md#l-change-control-rules) for CLI or record changes.
- For read-only smoke checks, use `gsa --help`, `gsa -Qt`, `gsa -Sl @git`, or `gsa -Ma` as applicable. Source-backed commands need the corresponding configured catalog or workspace.
- Use a targeted Cargo test or shell fixture before the full validation block. The shell battery defaults to installed `/usr/bin/gsa`. Report any candidate-binary override or skipped real-tree checks.
- Keep fixture runs separate from live builds or transactions. For performance comparisons, use the harnesses in [tools/perf](../../tools/perf), pair baseline and candidate runs under the same conditions, and report median and interquartile range. Prefer counters such as system calls or instructions when wall time is noisy.
