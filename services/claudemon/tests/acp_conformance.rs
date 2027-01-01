//! The shared ACP driver against a fake agent: a shell script that speaks
//! ACP on stdio, logs every line it receives, and behaves as its env and
//! each prompt's text tell it to (`WAIT`, `PERM`, `REFUSE`, `DIE`,
//! `FOREIGN`, else echo).
//!
//! `HOME` points at a temp dir under `CARGO_TARGET_TMPDIR` for the whole
//! binary, so session sidecars never touch the real `~/.workspacer`.
#![cfg(unix)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use claudemon::providers::acp_agent::{spawn_session, SpawnConfig};
use claudemon::providers::Facade;
use claudemon::session::state::{Provider, SessionMode};
use claudemon::session::store::{Delivery, ManagedDecision, ManagedPermissionSwitch};
use claudemon::session::{ConversationStore, MessageOutcome, SessionStore};

const AGENT: &str = r#"#!/bin/sh
[ -n "$IGNORE_TERM" ] && trap '' TERM
[ -n "$PIDFILE" ] && echo $$ > "$PIDFILE"
if [ -n "$SILENT" ]; then
  echo "waiting for a login that never comes" >&2
  while :; do sleep 1; done
fi
[ -z "$CAPS" ] && CAPS='{}'
emit() { printf '%s\n' "$1"; }
reply() { emit "{\"jsonrpc\":\"2.0\",\"id\":$1,\"result\":$2}"; }
update() { emit "{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"sessionId\":\"$sid\",\"update\":$1}}"; }
say() { update "{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"$1\"}}"; }
prompt=""
perm=0
sid=acp-1
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      if [ "$VERSION" = none ]; then
        reply "$id" "{\"agentCapabilities\":$CAPS}"
      else
        reply "$id" "{\"protocolVersion\":${VERSION:-1},\"agentCapabilities\":$CAPS}"
      fi ;;
    *'"method":"session/new"'*)
      reply "$id" "{\"sessionId\":\"acp-1\"$EXTRA}" ;;
    *'"method":"session/load"'*)
      if [ -n "$LOAD_FAIL" ]; then
        emit "{\"jsonrpc\":\"2.0\",\"id\":$id,\"error\":{\"code\":-32002,\"message\":\"no such session\"}}"
      else
        sid=$(printf '%s' "$line" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p')
        update '{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"old question"}}'
        # A long history: LOAD_STEPS more updates, LOAD_GAP seconds apart.
        n=0
        while [ "$n" -lt "${LOAD_STEPS:-0}" ]; do
          sleep "$LOAD_GAP"
          n=$((n+1))
          say "old step $n"
        done
        if [ -n "$LOAD_HANG" ]; then
          echo "stuck reading the history" >&2
          while :; do sleep 1; done
        fi
        say "old answer"
        reply "$id" "{\"loaded\":true$EXTRA}"
      fi ;;
    *'"method":"session/resume"'*)
      sid=$(printf '%s' "$line" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p')
      reply "$id" "{\"resumed\":true$EXTRA}" ;;
    *'"method":"session/set_mode"'*)
      [ -n "$MODE_DELAY" ] && sleep "$MODE_DELAY"
      reply "$id" '{}' ;;
    *'"method":"session/set_model"'*|*'"method":"session/set_config_option"'*|*'"method":"session/close"'*)
      reply "$id" '{}' ;;
    *'"method":"session/cancel"'*)
      if [ -n "$prompt" ]; then
        [ -n "$CANCEL_DELAY" ] && sleep "$CANCEL_DELAY"
        reply "$prompt" '{"stopReason":"cancelled"}'
        prompt=""
      fi ;;
    *'"method":"session/prompt"'*)
      prompt=$id
      case "$line" in
        *WAIT*) ;;
        *PERM*)
          perm=$((perm+1))
          emit "{\"jsonrpc\":\"2.0\",\"id\":\"perm-$perm\",\"method\":\"session/request_permission\",\"params\":{\"sessionId\":\"acp-1\",\"toolCall\":{\"toolCallId\":\"t$perm\",\"title\":\"Run ls\",\"kind\":\"execute\"},\"options\":[{\"optionId\":\"allow\",\"name\":\"Allow\",\"kind\":\"allow_once\"},{\"optionId\":\"always\",\"name\":\"Always allow ls\",\"kind\":\"allow_always\"},{\"optionId\":\"reject\",\"name\":\"Reject\",\"kind\":\"reject_once\"}]}}" ;;
        *REFUSE*)
          reply "$id" '{"stopReason":"refusal"}'
          prompt="" ;;
        *DIE*)
          echo "boom: the agent fell over" >&2
          exit 3 ;;
        *LINGER*)
          exec >&-
          sleep 1
          exit 3 ;;
        *FLOOD*)
          # A 9 MiB line with no JSON-RPC meaning, then an ordinary reply.
          head -c 9437184 /dev/zero | tr '\0' 'x'
          printf '\n'
          say "after the flood"
          reply "$id" '{"stopReason":"end_turn"}'
          prompt="" ;;
        *FOREIGN*)
          emit '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"acp-other","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"leaked"}}}}'
          say "mine"
          reply "$id" '{"stopReason":"end_turn"}'
          prompt="" ;;
        *)
          text=$(printf '%s' "$line" | sed -n 's/.*"text":"\([^"]*\)".*/\1/p')
          say "echo: $text"
          reply "$id" '{"stopReason":"end_turn"}'
          prompt="" ;;
      esac ;;
    *'"perm-'*)
      case "$line" in
        *'"cancelled"'*) ;;
        *)
          opt=$(printf '%s' "$line" | sed -n 's/.*"optionId":"\([^"]*\)".*/\1/p')
          say "approved $opt"
          reply "$prompt" '{"stopReason":"end_turn"}'
          prompt="" ;;
      esac ;;
  esac
done
if [ -n "$IGNORE_TERM" ]; then
  while :; do sleep 1; done
fi
"#;

/// The temp home every test in this binary shares, set before any driver
/// can resolve `~`.
fn home() -> &'static Path {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("acp-conformance-home-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("HOME", &dir);
        dir
    })
}

struct Fake {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    log: PathBuf,
    store: SessionStore,
    conv: ConversationStore,
    sid: String,
}

fn fake_agent(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("fake-acp-agent");
    std::fs::write(&path, AGENT).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn config(sid: &str, dir: &Path, env: &[(&str, &str)]) -> SpawnConfig {
    let mut vars: HashMap<String, String> = env
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    vars.insert("LOG".into(), dir.join("agent.log").to_string_lossy().into());
    SpawnConfig {
        session_id: sid.into(),
        cwd: dir.to_string_lossy().into(),
        agent: "fake".into(),
        name: "Fake Agent".into(),
        command: fake_agent(dir).to_string_lossy().into(),
        args: vec![],
        env: vars,
        model: None,
        effort: None,
        permission_mode: None,
        resume: None,
        require_resume: false,
        yolo: false,
        facade: Facade::default(),
        used: Default::default(),
        handshake_timeout_ms: None,
    }
}

fn start(sid: &str, env: &[(&str, &str)], tweak: impl FnOnce(&mut SpawnConfig)) -> Fake {
    home();
    let tmp = tempfile::Builder::new()
        .prefix("acp")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    let dir = tmp.path().to_path_buf();
    let mut cfg = config(sid, &dir, env);
    tweak(&mut cfg);
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.register_managed(sid, &cfg.cwd, Provider::Acp);
    spawn_session(store.clone(), conv.clone(), cfg);
    Fake {
        log: dir.join("agent.log"),
        _tmp: tmp,
        dir,
        store,
        conv,
        sid: sid.into(),
    }
}

async fn settles(mut cond: impl FnMut() -> bool) -> bool {
    for _ in 0..1000 {
        if cond() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    cond()
}

impl Fake {
    fn sent(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn sent_method(&self, method: &str) -> Vec<String> {
        let needle = format!("\"method\":\"{method}\"");
        self.sent()
            .into_iter()
            .filter(|l| l.contains(&needle))
            .collect()
    }

    fn pane(&self) -> String {
        format!("{:?}", self.conv.snapshot(&self.sid))
    }

    fn mode(&self) -> Option<SessionMode> {
        self.store.get(&self.sid).map(|s| s.mode)
    }

    fn has_card(&self) -> bool {
        self.store
            .get(&self.sid)
            .is_some_and(|s| s.pending().is_some())
    }

    async fn send(&self, text: &str) {
        self.send_with(text, Delivery::Steer).await;
    }

    async fn send_with(&self, text: &str, delivery: Delivery) {
        assert!(
            settles(|| matches!(
                self.store
                    .submit_message_with(&self.sid, text.into(), delivery),
                MessageOutcome::Sent
            ))
            .await,
            "the driver took the message"
        );
    }

    async fn pane_has(&self, text: &str) {
        assert!(
            settles(|| self.pane().contains(text)).await,
            "expected {text:?} in the pane: {}",
            self.pane()
        );
    }

    async fn idle(&self) {
        assert!(
            settles(|| self.mode() == Some(SessionMode::Input) && !self.has_card()).await,
            "expected the turn to end, got {:?}",
            self.mode()
        );
    }

    async fn approval(&self) {
        assert!(
            settles(|| self.mode() == Some(SessionMode::Approval) && self.has_card()).await,
            "expected an approval card, got {:?}",
            self.mode()
        );
    }

    async fn switch_mode(&self, mode: &str) -> Result<String, String> {
        let (reply, verdict) = tokio::sync::oneshot::channel();
        assert!(self.store.submit_managed_permission_mode(
            &self.sid,
            ManagedPermissionSwitch {
                mode: mode.into(),
                reply,
            }
        ));
        tokio::time::timeout(Duration::from_secs(10), verdict)
            .await
            .expect("mode switch answered")
            .expect("driver alive")
    }

    async fn stop(&self) {
        self.store.terminate_managed(&self.sid);
        assert!(settles(|| !self.store.is_managed(&self.sid)).await);
    }
}

const HTTP_MCP: &str = r#"{"mcpCapabilities":{"http":true}}"#;

#[tokio::test(flavor = "multi_thread")]
async fn handshake_sends_version_capabilities_mcp_servers_and_instructions_once() {
    let fx = start("acp-handshake", &[("CAPS", HTTP_MCP)], |cfg| {
        cfg.facade = Facade {
            mcp_url: Some("http://127.0.0.1:9/mcp".into()),
            instructions: Some("ROLE BRIEF".into()),
        };
    });
    fx.send("hello").await;
    fx.pane_has("echo: ROLE BRIEF").await;
    fx.idle().await;

    let init = &fx.sent_method("initialize")[0];
    assert!(init.contains(r#""protocolVersion":1"#), "{init}");
    assert!(
        init.contains(r#""clientCapabilities":{"fs":{"readTextFile":false,"writeTextFile":false},"terminal":false}"#),
        "{init}"
    );
    let new = &fx.sent_method("session/new")[0];
    assert!(new.contains(r#""name":"workspacer""#), "{new}");
    assert!(
        new.contains(r#""type":"http""#) && new.contains(r#""headers":[]"#),
        "{new}"
    );
    assert!(new.contains("http://127.0.0.1:9/mcp"), "{new}");
    let first = &fx.sent_method("session/prompt")[0];
    assert!(first.contains(r#"ROLE BRIEF\n\nhello"#), "{first}");

    fx.send("again").await;
    fx.pane_has("echo: again").await;
    let second = &fx.sent_method("session/prompt")[1];
    assert!(
        !second.contains("ROLE BRIEF"),
        "instructions go once: {second}"
    );
    fx.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_without_http_mcp_gets_no_servers() {
    let fx = start("acp-no-mcp", &[], |cfg| {
        cfg.facade.mcp_url = Some("http://127.0.0.1:9/mcp".into());
    });
    fx.send("hi").await;
    fx.pane_has("echo: hi").await;
    let new = &fx.sent_method("session/new")[0];
    assert!(new.contains(r#""mcpServers":[]"#), "{new}");
    // And the session says its tools are missing, rather than failing later.
    fx.pane_has("Workspacer's tools are not available").await;
    fx.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_protocol_version_is_version_one() {
    let fx = start("acp-noversion", &[("VERSION", "none")], |_| {});
    fx.send("hi").await;
    fx.pane_has("echo: hi").await;
    fx.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_speaks_only_a_newer_version_is_refused() {
    let fx = start("acp-newer", &[("VERSION", "2")], |_| {});
    fx.pane_has("version 2").await;
    assert!(fx.pane().contains("Fake Agent"), "{}", fx.pane());
    assert!(settles(|| !fx.store.is_managed(&fx.sid)).await);
    assert!(fx.sent_method("session/new").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn permissions_round_trip_allow_and_always() {
    let fx = start("acp-perm", &[], |_| {});
    fx.send("PERM one").await;
    fx.approval().await;
    assert!(fx.store.submit_managed_decision(&fx.sid, true));
    fx.pane_has("approved allow").await;
    fx.idle().await;
    let answer = fx
        .sent()
        .into_iter()
        .find(|l| l.contains("\"perm-1\""))
        .unwrap();
    assert!(
        answer.contains(r#""result":{"outcome":{"optionId":"allow","outcome":"selected"}}"#),
        "{answer}"
    );

    fx.send("PERM two").await;
    fx.approval().await;
    assert!(fx.store.submit_managed_decision(
        &fx.sid,
        ManagedDecision {
            approve: true,
            always_option: Some("perm-2:0".into()),
            ..Default::default()
        }
    ));
    fx.pane_has("approved always").await;
    fx.idle().await;
    fx.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_cancels_the_turn_and_a_parked_approval() {
    let fx = start("acp-cancel", &[], |_| {});
    fx.send("WAIT here").await;
    assert!(settles(|| fx.mode() == Some(SessionMode::Responding)).await);
    assert!(fx.store.interrupt_managed(&fx.sid));
    fx.idle().await;
    let cancel = &fx.sent_method("session/cancel")[0];
    assert!(!cancel.contains("\"id\""), "a notification: {cancel}");

    fx.send("PERM then stop").await;
    fx.approval().await;
    assert!(fx.store.interrupt_managed(&fx.sid));
    fx.idle().await;
    // The turn can end on the cancel alone, before the agent reads this.
    let answer = || fx.sent().into_iter().find(|l| l.contains("\"perm-1\""));
    assert!(settles(|| answer().is_some()).await);
    let answer = answer().unwrap();
    assert!(
        answer.contains(r#""result":{"outcome":{"outcome":"cancelled"}}"#),
        "{answer}"
    );
    fx.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn send_now_runs_the_new_message_after_cancelling() {
    let fx = start("acp-now", &[], |_| {});
    fx.send("WAIT first").await;
    assert!(settles(|| fx.mode() == Some(SessionMode::Responding)).await);
    fx.send_with("second", Delivery::Now).await;
    fx.pane_has("echo: second").await;
    fx.idle().await;
    assert_eq!(fx.sent_method("session/cancel").len(), 1);
    fx.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn send_now_clears_the_card_while_the_cancelled_turn_winds_down() {
    let fx = start("acp-now-card", &[("CANCEL_DELAY", "2")], |_| {});
    fx.send("PERM first").await;
    fx.approval().await;
    fx.send_with("second", Delivery::Now).await;
    // Well before the agent answers the cancelled prompt (2s), the card is gone.
    assert!(
        settles(|| !fx.has_card() && fx.mode() == Some(SessionMode::Responding)).await,
        "the card clears at once, got {:?}",
        fx.mode()
    );
    assert!(
        !fx.pane().contains("echo: second"),
        "the cancelled turn is still winding down"
    );
    fx.pane_has("echo: second").await;
    fx.idle().await;
    fx.stop().await;
}

const MODELS_AND_MODES: &str = r#","models":{"currentModelId":"m1","availableModels":[{"modelId":"m1","name":"M1"},{"modelId":"m2","name":"M2"}]},"modes":{"currentModeId":"default","availableModes":[{"id":"default","name":"Default"},{"id":"plan","name":"Plan"}]}"#;

#[tokio::test(flavor = "multi_thread")]
async fn a_launch_model_and_mode_are_sent_when_the_agent_runs_others() {
    let fx = start("acp-launch-model", &[("EXTRA", MODELS_AND_MODES)], |cfg| {
        cfg.model = Some("m2".into());
        cfg.permission_mode = Some("plan".into());
    });
    assert!(settles(|| !fx.sent_method("session/set_model").is_empty()).await);
    let set_model = &fx.sent_method("session/set_model")[0];
    assert!(set_model.contains(r#""modelId":"m2""#), "{set_model}");
    assert!(settles(|| !fx.sent_method("session/set_mode").is_empty()).await);
    let set_mode = &fx.sent_method("session/set_mode")[0];
    assert!(set_mode.contains(r#""modeId":"plan""#), "{set_mode}");
    assert!(
        settles(|| fx
            .store
            .get(&fx.sid)
            .is_some_and(|s| s.permission_mode.as_deref() == Some("plan")))
        .await
    );
    fx.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ask_after_full_access_returns_to_the_starting_mode() {
    let modes = r#","modes":{"currentModeId":"auto","availableModes":[{"id":"read-only","name":"Read Only"},{"id":"auto","name":"Auto"},{"id":"full-access","name":"Full Access"}]}"#;
    let fx = start("acp-ask-back", &[("EXTRA", modes)], |_| {});
    fx.send("hi").await;
    fx.pane_has("echo: hi").await;
    assert!(
        fx.sent_method("session/set_mode").is_empty(),
        "already where the launch asked"
    );

    assert_eq!(
        fx.switch_mode("bypassPermissions").await.unwrap(),
        "bypassPermissions"
    );
    assert!(fx.sent_method("session/set_mode")[0].contains(r#""modeId":"full-access""#));
    assert_eq!(fx.switch_mode("default").await.unwrap(), "default");
    let back = &fx.sent_method("session/set_mode")[1];
    assert!(back.contains(r#""modeId":"auto""#), "{back}");
    assert!(fx.switch_mode("acceptEdits").await.is_err());
    fx.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ask_while_the_launch_mode_is_still_switching_still_asks() {
    let modes = r#","modes":{"currentModeId":"auto","availableModes":[{"id":"read-only","name":"Read Only"},{"id":"auto","name":"Auto"},{"id":"full-access","name":"Full Access"}]}"#;
    let fx = start(
        "acp-ask-early",
        &[("EXTRA", modes), ("MODE_DELAY", "1")],
        |cfg| cfg.yolo = true,
    );
    // Ask before the agent has answered the launch's switch to Full Access.
    let mut verdict = Err(String::new());
    for _ in 0..200 {
        if !fx.sent_method("session/set_mode").is_empty() {
            verdict = fx.switch_mode("default").await;
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(verdict.as_deref(), Ok("default"));
    let switches = fx.sent_method("session/set_mode");
    assert_eq!(
        switches.len(),
        2,
        "Ask follows the launch's switch: {switches:?}"
    );
    assert!(switches[0].contains(r#""modeId":"full-access""#));
    assert!(switches[1].contains(r#""modeId":"auto""#));
    assert_eq!(
        fx.store
            .get(&fx.sid)
            .and_then(|s| s.permission_mode)
            .as_deref(),
        Some("default"),
        "the late answer to the launch's switch does not show Full access again"
    );
    fx.send("PERM").await;
    fx.approval().await;
    fx.stop().await;
}

fn write_sidecar(sid: &str, acp_id: &str) {
    let dir = home().join(".workspacer").join("acp-sessions");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{sid}.json")),
        format!(r#"{{"acp_session_id":"{acp_id}","agent":"fake"}}"#),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_loads_the_session_without_resending_instructions() {
    let sid = "acp-resume-load";
    write_sidecar(sid, "acp-old");
    let fx = start(sid, &[("CAPS", r#"{"loadSession":true}"#)], |cfg| {
        cfg.resume = Some(sid.into());
        cfg.facade.instructions = Some("ROLE BRIEF".into());
    });
    fx.pane_has("old question").await;
    fx.pane_has("old answer").await;
    let load = &fx.sent_method("session/load")[0];
    assert!(load.contains(r#""sessionId":"acp-old""#), "{load}");
    assert!(fx.sent_method("session/new").is_empty());
    fx.send("next").await;
    fx.pane_has("echo: next").await;
    let prompt = &fx.sent_method("session/prompt")[0];
    assert!(!prompt.contains("ROLE BRIEF"), "{prompt}");
    fx.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_load_starts_fresh_with_instructions_and_a_notice() {
    let sid = "acp-load-refused";
    write_sidecar(sid, "acp-gone");
    let fx = start(
        sid,
        &[("CAPS", r#"{"loadSession":true}"#), ("LOAD_FAIL", "1")],
        |cfg| {
            cfg.resume = Some(sid.into());
            cfg.facade.instructions = Some("ROLE BRIEF".into());
        },
    );
    fx.pane_has("could not resume the earlier session").await;
    assert!(fx.sent_method("session/load")[0].contains(r#""sessionId":"acp-gone""#));
    assert!(settles(|| !fx.sent_method("session/new").is_empty()).await);
    fx.send("next").await;
    fx.pane_has("echo: ROLE BRIEF").await;
    let prompt = &fx.sent_method("session/prompt")[0];
    assert!(prompt.contains(r#"ROLE BRIEF\n\nnext"#), "{prompt}");
    fx.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_never_starts_its_session_fails_in_time_with_its_output() {
    let fx = start("acp-silent", &[("SILENT", "1")], |cfg| {
        cfg.handshake_timeout_ms = Some(700);
    });
    fx.pane_has("Fake Agent did not start its session within 0.7 seconds")
        .await;
    fx.pane_has("waiting for a login that never comes").await;
    assert!(settles(|| !fx.store.is_managed(&fx.sid)).await);
}

/// A load replays the whole history: it may take far longer than the
/// start's deadline while it keeps sending, and only silence stops it.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_load_that_keeps_sending_is_not_cut_off() {
    let sid = "acp-load-long";
    write_sidecar(sid, "acp-long");
    let fx = start(
        sid,
        &[
            ("CAPS", r#"{"loadSession":true}"#),
            ("LOAD_STEPS", "8"),
            ("LOAD_GAP", "0.3"),
        ],
        |cfg| {
            cfg.resume = Some(sid.into());
            cfg.handshake_timeout_ms = Some(1000);
        },
    );
    // 2.4 s of history against a 1 s deadline.
    fx.pane_has("old step 8").await;
    fx.pane_has("old answer").await;
    fx.send("next").await;
    fx.pane_has("echo: next").await;
    assert!(fx.store.is_managed(&fx.sid));
    fx.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_load_that_goes_silent_fails_with_its_output() {
    let sid = "acp-load-hang";
    write_sidecar(sid, "acp-hang");
    let fx = start(
        sid,
        &[
            ("CAPS", r#"{"loadSession":true}"#),
            ("LOAD_STEPS", "3"),
            ("LOAD_GAP", "0.3"),
            ("LOAD_HANG", "1"),
        ],
        |cfg| {
            cfg.resume = Some(sid.into());
            cfg.handshake_timeout_ms = Some(700);
        },
    );
    fx.pane_has("old step 3").await;
    fx.pane_has("Fake Agent sent nothing for 0.7 seconds while loading the earlier session")
        .await;
    fx.pane_has("stuck reading the history").await;
    assert!(settles(|| !fx.store.is_managed(&fx.sid)).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_longer_than_the_limit_is_dropped_and_the_session_goes_on() {
    let fx = start("acp-flood", &[], |_| {});
    fx.send("FLOOD").await;
    fx.pane_has("after the flood").await;
    fx.idle().await;
    fx.send("hi").await;
    fx.pane_has("echo: hi").await;
    fx.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn updates_for_another_acp_session_are_ignored() {
    let fx = start("acp-foreign", &[], |_| {});
    fx.send("FOREIGN").await;
    fx.pane_has("mine").await;
    fx.idle().await;
    assert!(!fx.pane().contains("leaked"), "{}", fx.pane());
    fx.stop().await;
}

/// `agy acp` as Antigravity's own client always drove it: a recorded
/// session is loaded even though the agent advertises no `loadSession`,
/// model and thinking level go through `session/set_config_option` even
/// though the session result offers no `configOptions`, and the protocol
/// version is not checked.
#[tokio::test(flavor = "multi_thread")]
async fn antigravity_keeps_load_config_options_and_any_version() {
    use claudemon::providers::antigravity;
    use claudemon::session::ModelSwitch;
    home();
    let tmp = tempfile::Builder::new()
        .prefix("agy")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    let dir = tmp.path().to_path_buf();
    let sid = "agy-conformance";
    antigravity::record_acp_session("agy-conformance-before", "agy-old");
    let env: HashMap<String, String> = [
        ("LOG", dir.join("agent.log").to_string_lossy().into_owned()),
        ("VERSION", "2".to_owned()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    let cfg = antigravity::SpawnConfig {
        session_id: sid.into(),
        cwd: dir.to_string_lossy().into(),
        bin: fake_agent(&dir).to_string_lossy().into(),
        model: Some("gemini-3-pro".into()),
        effort: Some("high".into()),
        permission_mode: None,
        resume: Some("agy-conformance-before".into()),
        require_resume: false,
        extra_args: vec![],
        skill_roots: vec![],
        env,
        yolo: false,
        facade: Facade::default(),
        used: Default::default(),
    };
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.register_managed(sid, &cfg.cwd, Provider::Antigravity);
    antigravity::spawn_session(store.clone(), conv.clone(), cfg);
    let fx = Fake {
        log: dir.join("agent.log"),
        _tmp: tmp,
        dir,
        store,
        conv,
        sid: sid.into(),
    };
    fx.pane_has("old answer").await;
    let load = &fx.sent_method("session/load")[0];
    assert!(load.contains(r#""sessionId":"agy-old""#), "{load}");
    assert!(fx.sent_method("session/new").is_empty());
    assert!(settles(|| fx.sent_method("session/set_config_option").len() >= 2).await);
    let opts = fx.sent_method("session/set_config_option");
    assert!(
        opts[0].contains(r#""configId":"model""#) && opts[0].contains(r#""value":"gemini-3-pro""#),
        "{opts:?}"
    );
    assert!(
        opts[1].contains(r#""configId":"thought_level""#) && opts[1].contains(r#""value":"high""#),
        "{opts:?}"
    );
    assert!(fx.sent_method("session/set_model").is_empty());

    let switched = fx
        .store
        .set_managed_model_confirmed(
            sid,
            ModelSwitch {
                model: Some("gemini-3-flash".into()),
                effort: Some("low".into()),
            },
            Duration::from_secs(10),
        )
        .await;
    assert!(matches!(switched, Some(Ok(()))), "{switched:?}");
    let opts = fx.sent_method("session/set_config_option");
    assert_eq!(opts.len(), 4, "{opts:?}");
    assert!(opts[2].contains(r#""value":"gemini-3-flash""#), "{opts:?}");
    assert!(
        opts[3].contains(r#""configId":"thought_level""#) && opts[3].contains(r#""value":"low""#),
        "{opts:?}"
    );
    fx.send("hi").await;
    fx.pane_has("echo: hi").await;
    fx.stop().await;
    let _ = &fx.dir;
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_on_an_agent_without_load_starts_fresh_with_instructions_and_a_notice() {
    let sid = "acp-resume-fresh";
    write_sidecar(sid, "acp-old");
    let fx = start(sid, &[], |cfg| {
        cfg.resume = Some(sid.into());
        cfg.facade.instructions = Some("ROLE BRIEF".into());
    });
    fx.pane_has("cannot resume").await;
    assert!(settles(|| !fx.sent_method("session/new").is_empty()).await);
    fx.send("next").await;
    fx.pane_has("echo: ROLE BRIEF").await;
    let prompt = &fx.sent_method("session/prompt")[0];
    assert!(prompt.contains(r#"ROLE BRIEF\n\nnext"#), "{prompt}");
    // The new ACP session is what a later resume loads.
    let sidecar = std::fs::read_to_string(
        home()
            .join(".workspacer")
            .join("acp-sessions")
            .join(format!("{sid}.json")),
    )
    .unwrap();
    assert!(sidecar.contains("acp-1"), "{sidecar}");
    fx.stop().await;
}

/// One strict-resume case: session id, recorded agent session, agent env,
/// expected pane text.
type StrictCase = (
    &'static str,
    Option<&'static str>,
    Vec<(&'static str, &'static str)>,
    &'static str,
);

/// A resume that must rejoin its conversation (`require_resume`) never
/// starts fresh: with no recorded session, an agent that cannot load one, or
/// a refused load, the session ends with an error and no `session/new`.
#[tokio::test(flavor = "multi_thread")]
async fn a_required_resume_never_starts_fresh() {
    let cases: [StrictCase; 3] = [
        (
            "acp-strict-unrecorded",
            None,
            vec![("CAPS", r#"{"loadSession":true}"#)],
            "no earlier Fake Agent session was recorded",
        ),
        (
            "acp-strict-noload",
            Some("acp-old"),
            vec![],
            "cannot resume an earlier session",
        ),
        (
            "acp-strict-refused",
            Some("acp-gone"),
            vec![("CAPS", r#"{"loadSession":true}"#), ("LOAD_FAIL", "1")],
            "could not resume the earlier session",
        ),
    ];
    for (sid, recorded, env, expected) in cases {
        if let Some(acp_id) = recorded {
            write_sidecar(sid, acp_id);
        }
        let fx = start(sid, &env, |cfg| {
            cfg.resume = Some(sid.into());
            cfg.require_resume = true;
        });
        fx.pane_has(expected).await;
        fx.pane_has("it was not started fresh").await;
        assert!(settles(|| !fx.store.is_managed(&fx.sid)).await, "{sid}");
        assert!(fx.sent_method("session/new").is_empty(), "{sid}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_kills_an_agent_that_ignores_term() {
    let pidfile_dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let pidfile = pidfile_dir.path().join("pid");
    let pidfile_str = pidfile.to_string_lossy().into_owned();
    let fx = start(
        "acp-stubborn",
        &[("IGNORE_TERM", "1"), ("PIDFILE", &pidfile_str)],
        |_| {},
    );
    fx.send("hi").await;
    fx.pane_has("echo: hi").await;
    let pid = std::fs::read_to_string(&pidfile).unwrap().trim().to_owned();
    let alive = |pid: &str| {
        std::process::Command::new("kill")
            .args(["-0", pid])
            .status()
            .is_ok_and(|s| s.success())
    };
    assert!(alive(&pid));
    fx.store.terminate_managed(&fx.sid);
    assert!(
        settles(|| !alive(&pid)).await,
        "the agent ignored TERM and outlived Stop"
    );
    let _ = &fx.dir;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_exiting_mid_turn_shows_an_error() {
    let fx = start("acp-dies", &[], |_| {});
    fx.send("DIE now").await;
    fx.pane_has("exited mid-turn").await;
    assert!(
        fx.pane().contains("boom"),
        "stderr is in the error: {}",
        fx.pane()
    );
    assert!(settles(|| !fx.store.is_managed(&fx.sid)).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_an_agent_is_sent_as_it_dies_is_told() {
    let fx = start("acp-lingers", &[], |_| {});
    fx.send("LINGER now").await;
    let mut taken = 0;
    while fx.store.is_managed(&fx.sid) {
        let text = format!("word {taken};");
        let sent = fx.store.submit_message_with(&fx.sid, text, Delivery::Steer);
        taken += usize::from(matches!(sent, MessageOutcome::Sent));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let pane = fx.pane();
    let lost = (0..taken).filter(|n| !pane.contains(&format!("word {n};")));
    assert_eq!(lost.count(), 0, "of {taken}: {pane}");
    assert_eq!(pane.contains("stopped before it got"), taken > 0, "{pane}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_earns_a_notice() {
    let fx = start("acp-refusal", &[], |_| {});
    fx.send("REFUSE this").await;
    fx.pane_has("refused").await;
    fx.idle().await;
    fx.stop().await;
}
