//! `gsa-sched` — the lane supervisor half of the native engine
//! (`docs/design/gsa-contract.md` §F, §I, §K; docs/plans/plan-native-pm.md §3.1).
//!
//! - [`budget`]: the `docs/design/portability.md` intensity formulas as data.
//! - [`codec`]: the typed lane-result wire (`v2 …`) with atomic publication.
//! - [`machine`]: the dispatch state machine — build-order readiness,
//!   core-solo / build-tools band invariants, and the failure policy
//!   (cone-stop default, `--fail-fast`, deferral).
//! - [`progress`]: the ONE projection of the event stream into the run's
//!   plan order and settled rows — the shared source of the live dashboard's
//!   tallies and the run record (contract §H one-record rule).
//! - [`signals`]: signal receipt, the teardown grace window, process-group
//!   signalling.
//! - [`lock`]: the run lock, write-time ownership (rule 19), orphan sweeps,
//!   and the `--stale-lock-check` pacman-lock probe.
//! - [`supervisor`]: the event-driven driver that ties them together.

pub mod budget;
pub mod codec;
pub mod lock;
pub mod machine;
pub mod progress;
pub mod resources;
pub mod signals;
pub mod supervisor;
