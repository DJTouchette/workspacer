//! claudemon — library surface used by the binary and by integration tests.
//!
//! The binary at `src/main.rs` is a thin entry point; the real code lives
//! in these modules. Exposing them via `lib.rs` lets us write integration
//! tests (`tests/*.rs`) and visual previews without redundantly duplicating
//! file references.

pub mod agent_shim;
pub mod background_process;
pub mod child_env;
#[cfg(unix)]
pub mod child_group;
#[cfg(windows)]
#[path = "wrapper/pty_windows_job.rs"]
pub mod child_job;
pub mod cli;
pub mod daemon;
pub mod execution;
pub mod harness_bin;
pub mod memory;
pub mod protocol;
pub mod provider_group;
pub mod providers;
pub mod search_path;
pub mod session;
pub mod session_load;
pub mod shell_jobs;
pub mod store;
/// Test-only scratch paths (see the module docs): one pruned directory for
/// every throwaway sqlite file the suites create, instead of loose /tmp debris.
pub mod testtmp;
pub mod tied_child;
pub mod tui;
pub mod wrapper;
