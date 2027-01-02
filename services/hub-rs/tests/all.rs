//! Every integration test, as one program. Each file used to link the whole
//! backend into a program of its own: about 105 links, most of what CI waited
//! for. Run one file with `cargo test --test all files::`.
//!
//! `bus_latency` stays apart: only an optimized build of it means anything.

/// `--exact` name of a test in the calling module, for a test that runs itself
/// again as a child process. A name that matches nothing runs no test and still
/// exits with success, so never write the module out by hand.
macro_rules! exact_name {
    ($test:expr) => {
        module_path!()
            .split_once("::")
            .map(|(_, module)| format!("{module}::{}", $test))
            .unwrap()
    };
}

/// A process runs one engine at a time. `cargo nextest` gives each test a process
/// of its own; under `cargo test` they share this one, so a test that starts an
/// engine in its own process holds this until the engine is gone.
static ENGINE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

mod agent_lifecycle;
mod agent_spawn;
mod agents_as_tools;
mod analytics;
mod auth;
mod auth_composition;
mod auto_titles;
mod backend_hooks;
mod backend_owner;
mod background_agents;
mod background_tasks;
mod boards;
mod briefs;
mod browser;
mod bus_remaining;
mod chat_items;
mod chat_retention;
mod cli;
mod codex_extras;
mod compatibility;
mod config;
mod config_changed;
mod corpus_duplicates;
mod corpus_ownership;
mod corpus_vocabulary;
mod embedded_engine;
mod engine_adapter;
mod federation;
mod files;
mod filewatch;
mod fleet_messages;
mod git;
mod harness_binaries;
mod headless_completeness;
mod history_controls;
mod http;
mod image_messages;
mod integration_spine;
mod jobs;
mod launch_instructions;
mod launch_prewarm;
mod layout;
mod legacy_preservation;
mod library;
mod lifecycle;
mod linked_search;
mod linked_workers;
mod live_streams;
mod local_integrations;
mod local_spawn;
mod lookout;
mod machine_power;
mod manager_replacements;
mod mcp;
mod mcp_sse;
mod memory_db;
mod message_queue;
mod models;
mod no_mcp_spawn;
mod outside_conversations;
mod paused_parents;
mod paused_sends;
mod persisted_ts_imports;
mod plugin_manager;
mod plugins;
mod prewarm_disconnect;
mod profile_sign_in;
mod profiles;
mod progress;
mod project_groups;
mod project_memory;
mod provider_parity;
mod provider_switch;
mod pty_elicitation;
mod pty_ownership;
mod quiescence;
mod receipt_confirmation;
mod remote_client;
mod repo_reader;
mod search;
mod services;
mod session_archive;
mod session_facade;
mod session_moves;
mod session_open;
mod session_read;
mod session_seen;
mod session_triage;
mod shutdown;
mod sidebar;
mod sidebar_first_list;
mod snapshot_routes;
mod snapshots;
mod spawn_cwd;
mod spawn_key_boundary;
mod spawn_plan;
mod stopped_chats;
mod stores;
mod supervisor_shutdown;
mod sweepguard;
mod task_store;
mod tcp_options;
mod terminals;
mod ticket_proposals;
mod ticket_writes;
mod ui_assets;
mod visible_terminal;
mod wakes;
mod work_queue;
mod worker_results;
mod workflow_artifacts;
mod workflow_runtime;
mod workflows;
mod worktrees;

/// Cargo no longer finds the files here by itself, so a file left out above
/// would never run.
#[test]
fn every_file_here_is_listed() {
    let mut files: Vec<String> = std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/tests"))
        .unwrap()
        .filter_map(|entry| {
            let name = entry.unwrap().file_name().into_string().unwrap();
            name.strip_suffix(".rs").map(str::to_owned)
        })
        .filter(|name| !matches!(name.as_str(), "all" | "bus_latency"))
        .collect();
    files.sort();
    let listed: Vec<&str> = include_str!("all.rs")
        .lines()
        .filter_map(|line| line.strip_prefix("mod ")?.strip_suffix(';'))
        .collect();
    assert_eq!(files, listed);
}
