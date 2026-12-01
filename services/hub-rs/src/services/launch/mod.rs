//! Launch: everything from "start a session" until it is ready.
//!
//! Owns the **Spawn plan** (`spawn_plan`), the spawn coordinator
//! (`agent_spawn`: admission, routing, worktree, journal), the launch
//! **lifecycle** until ready (`agent_lifecycle`), the session MCP facade,
//! **launch instructions** and skills, **Provider CLIs** (`harness_binaries`),
//! dispatch templates and the **model catalog** (`models`).
//!
//! Bus namespaces: `launch.*` (target: `spawn`, `fork`, `handoff*`,
//! `models`), `providers.*`. Today's `agents.spawn`/`agents.fork` and
//! `claude.models*` names are exceptions in `services::namespaces`.
pub mod agent_lifecycle;
pub mod agent_spawn;
pub mod dispatch_templates;
pub mod harness_binaries;
pub mod launch_instructions;
pub mod models;
pub mod session_facade;
pub mod spawn_plan;
