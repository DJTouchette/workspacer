use claudemon::daemon::{ServeConfig, embedded::Options as EngineOptions};
use workspacer_hub::{Options, backend::Backend};

#[tokio::test]
async fn cancelling_before_readiness_and_failed_initialization_both_release_the_engine() {
    let _guard = crate::ENGINE.lock().await;
    let directory = tempfile::tempdir().unwrap();
    let config = || ServeConfig {
        host: "127.0.0.1".into(),
        hook_port: 0,
        api_port: 0,
        db_path: directory.path().join("state.db"),
    };
    let engine = || EngineOptions {
        usage_poll_on_boot: Some(false),
    };
    // The GUI can quit before it has even polled the readiness future.
    let owner = Backend::prepare(config(), engine()).unwrap();
    owner.shutdown().await.unwrap();
    let mut owner = Backend::prepare(config(), engine()).unwrap();
    let mut invalid = Options::default();
    invalid.call_timeout = std::time::Duration::ZERO;
    assert!(owner.initialize(invalid).await.is_err());
    owner.shutdown().await.unwrap();
    // Neither path leaves callback addresses/SQLite ownership leased forever.
    let owner = Backend::start(config(), engine(), Options::default())
        .await
        .unwrap();
    assert!(owner.handle().ready().await.unwrap().is_none());
    owner.shutdown().await.unwrap();
}

#[test]
fn backend_database_lease_child() {
    let Some(path) = std::env::var_os("WKS_BACKEND_OWNER_DB") else {
        return;
    };
    let config = ServeConfig {
        host: "127.0.0.1".into(),
        hook_port: 0,
        api_port: 0,
        db_path: path.into(),
    };
    let options = EngineOptions {
        usage_poll_on_boot: Some(false),
    };
    match std::env::var("WKS_BACKEND_OWNER_CASE").unwrap().as_str() {
        "refuse" => {
            let error = match Backend::prepare(config, options) {
                Ok(owner) => {
                    drop(owner);
                    panic!("a second process acquired the same database")
                }
                Err(error) => error,
            };
            assert!(
                error.to_string().contains("database ownership unavailable"),
                "{error:#}"
            );
        }
        "acquire" => {
            let owner = Backend::prepare(config, options).unwrap();
            tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(owner.shutdown())
                .unwrap();
        }
        "drop" => {
            let owner = Backend::prepare(config, options).unwrap();
            drop(owner);
            std::fs::write(std::env::var_os("WKS_BACKEND_OWNER_READY").unwrap(), "held").unwrap();
            loop {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        _ => panic!("unknown lease fixture case"),
    }
}

#[tokio::test]
async fn persistent_database_has_one_cross_process_owner_and_uncertain_drop_keeps_lease() {
    use std::{
        process::{Command, Stdio},
        time::Duration,
    };
    let _guard = crate::ENGINE.lock().await;
    let root = tempfile::tempdir().unwrap();
    let database = root.path().join("state.db");
    let config = || ServeConfig {
        host: "127.0.0.1".into(),
        hook_port: 0,
        api_port: 0,
        db_path: database.clone(),
    };
    let child = |case: &str| {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                &exact_name!("backend_database_lease_child"),
                "--nocapture",
            ])
            .env("WKS_BACKEND_OWNER_DB", &database)
            .env("WKS_BACKEND_OWNER_CASE", case);
        command
    };
    let owner = Backend::prepare(
        config(),
        EngineOptions {
            usage_poll_on_boot: Some(false),
        },
    )
    .unwrap();
    let refused = child("refuse").output().unwrap();
    assert!(
        refused.status.success(),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    owner.shutdown().await.unwrap();
    assert!(
        root.path().join("state.db.rust-owner.lock").exists(),
        "dropping an owner must not unlink the shared lock inode"
    );
    let acquired = child("acquire").output().unwrap();
    assert!(
        acquired.status.success(),
        "{}",
        String::from_utf8_lossy(&acquired.stderr)
    );
    struct Guard(std::process::Child);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let ready = root.path().join("dropped-owner");
    let mut held = Guard(
        child("drop")
            .env("WKS_BACKEND_OWNER_READY", &ready)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        while !ready.exists() {
            assert!(
                held.0.try_wait().unwrap().is_none(),
                "lease holder exited before readiness"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let refused = child("refuse").output().unwrap();
    assert!(
        refused.status.success(),
        "unconfirmed Drop released its lock: {}",
        String::from_utf8_lossy(&refused.stderr)
    );
    held.0.kill().unwrap();
    held.0.wait().unwrap();
    let acquired = child("acquire").output().unwrap();
    assert!(
        acquired.status.success(),
        "crashed owner lock was not released: {}",
        String::from_utf8_lossy(&acquired.stderr)
    );
}

/// A whole server-mode host, with every service of its own running, left
/// alone: it goes to sleep, and a job with a next run keeps it up.
#[tokio::test]
async fn an_idle_server_mode_host_goes_to_sleep_and_a_scheduled_job_keeps_it_up() {
    use serde_json::{Value, json};
    use std::time::Duration;
    use workspacer_hub::services::topology::idle_host::Config;
    let _guard = crate::ENGINE.lock().await;
    let root = tempfile::tempdir().unwrap();
    let (config, data, home) = (
        root.path().join("config"),
        root.path().join("data"),
        root.path().join("home"),
    );
    for directory in [&config, &data, &home] {
        std::fs::create_dir_all(directory).unwrap();
    }
    // The shortest grace there is.
    std::fs::write(
        config.join("config.yaml"),
        "server:\n  idleGraceSeconds: 10\n",
    )
    .unwrap();
    // Someone else's agent on this machine, not started by the hub.
    #[cfg(target_os = "linux")]
    let bystander = {
        // A copy of the shell, waiting on a pipe nobody writes. (Not `sleep`:
        // where that is one binary of many tools, it runs only by its name.)
        let program = root.path().join("claude");
        std::fs::copy("/bin/sh", &program).unwrap();
        let script =
            r#"mkfifo "$1" && { "$0" -c 'read x < "$0"' "$1" >/dev/null 2>&1 & echo $!; }"#;
        let started = std::process::Command::new("sh")
            .args(["-c", script])
            .arg(&program)
            .arg(root.path().join("never"))
            .output()
            .unwrap();
        let pid = String::from_utf8(started.stdout).unwrap();
        pid.trim().parse::<i32>().unwrap()
    };
    let mut options = Options::default();
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.token = "idle-host".into();
    options.config_dir = Some(config);
    options.data_dir = Some(data.clone());
    options.jobs_file = Some(data.join("jobs.json"));
    options.home_dir = Some(home);
    options.server_mode = Some(Config {
        sample: Duration::from_millis(200),
        ..Config::default()
    });
    let owner = Backend::start(
        ServeConfig {
            host: "127.0.0.1".into(),
            hook_port: 0,
            api_port: 0,
            db_path: root.path().join("state.db"),
        },
        EngineOptions {
            usage_poll_on_boot: Some(false),
        },
        options,
    )
    .await
    .unwrap();
    let address = owner.handle().ready().await.unwrap().unwrap();
    let http = reqwest::Client::new();
    // Asking does not wake it.
    let status = async || {
        http.get(format!("http://{address}/debug/quiesce-status"))
            .bearer_auth("idle-host")
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    let asleep = tokio::time::timeout(Duration::from_secs(60), async {
        while status().await["phase"] != "QUIESCED" {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
    if asleep.await.is_err() {
        panic!("still awake: {}", status().await);
    }
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{bystander}/stat")).unwrap();
        assert!(stat.contains("(claude) S"), "{stat}");
        unsafe { libc::kill(bystander, libc::SIGKILL) };
    }

    let client = workspacer_hub::client::Client::connect(&owner.handle())
        .await
        .unwrap();
    client
        .call(
            "jobs.upsert",
            json!({"name":"weekly","enabled":true,
                "trigger":{"kind":"interval","everyMinutes":7 * 24 * 60},
                "action":{"kind":"shell","shell":{"command":"true"}}}),
        )
        .await
        .unwrap();
    client.close();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let status = status().await;
            let blockers = status["blockers"].as_array().unwrap();
            if status["phase"] == "ACTIVE"
                && blockers.iter().any(|b| b["kind"] == "job-scheduled")
                && blockers.len() == 1
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("the job keeps it awake");
    owner.shutdown().await.unwrap();
}
