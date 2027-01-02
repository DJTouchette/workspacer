//! How long this machine keeps its chats and the tool output in them
//! (`chats.retention`, `chats.setRetention`), and backups of them
//! (`chats.backup`, `chats.importBackup`), with the saved notes ([`notes`]).
//!
//! The engine does the work: it knows each chat's age and what the user
//! agreed to. It asks the hub, as its [`Host`], what the settings say, which
//! sessions are still needed ([`super::wanted`]), and to delete one, which
//! goes the same way as deleting it from History. The methods are the
//! owner's alone (bus owner gate) and answer for this machine only.
use super::{
    fleet_hooks::ManagerLineage,
    live_controls::{Expire, Expired},
    wanted::Wanted,
};
use crate::{
    Caller,
    services::{
        Services,
        shell::{
            chat_keeping::{self, Keeping},
            config::Config,
        },
    },
};
use anyhow::{Context as _, Result, bail, ensure};
use claudemon::{
    daemon::embedded::{Command, EmbeddedClient},
    session::conversation::retention::{Host, Policy},
};
use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
};
use workspacer_kernel::methods;

mod drafts;
mod notes;
mod words;

/// What the engine does with the chats now: `backup`, `import`, `expiry` or
/// `tool_output`, or nothing. Cheap: it is asked every few seconds.
pub(crate) async fn at_work(engine: &EmbeddedClient) -> Result<Option<String>> {
    let answer = request(engine, "GET", "/chats/retention/work", None).await?;
    Ok(answer["work"]["what"].as_str().map(str::to_owned))
}

async fn request(
    engine: &EmbeddedClient,
    method: &str,
    path: &str,
    payload: Option<Value>,
) -> Result<Value> {
    let asked = engine.request(Command::Request {
        method: method.into(),
        path: path.into(),
        payload,
    });
    asked.await.map_err(|error| reason(&error))
}

/// The engine words its refusals for the user; the status before them is for
/// a log.
fn reason(error: &anyhow::Error) -> anyhow::Error {
    let said = format!("{error:#}");
    let worded = said
        .strip_prefix("daemon returned ")
        .and_then(|said| said.split_once(": "));
    anyhow::anyhow!("{}", worded.map_or(said.as_str(), |(_, worded)| worded))
}

fn read(config: &Config) -> Result<Keeping, String> {
    let config = config.read().map_err(|error| error.to_string())?;
    chat_keeping::read(&config)
}

fn policy(keeping: &Keeping) -> Policy {
    let days = |days: u32| (days > 0).then_some(days);
    let folder = &keeping.backup_folder;
    Policy {
        keep_days: days(keeping.keep_days),
        tool_output_days: days(keeping.tool_output_days),
        backup_to: (!folder.is_empty()).then(|| PathBuf::from(folder)),
    }
}

/// The hub as the engine asks it. It holds the engine too, so the engine gets
/// only [`Asked`].
struct Keeper {
    hub: crate::Handle,
    config: Arc<Config>,
    wanted: Wanted,
    lineage: Option<Arc<dyn ManagerLineage>>,
    expire: Expire,
}

impl Keeper {
    /// Only once the hub is up has every context said what it needs.
    async fn wanted(&self) -> Result<HashSet<String>> {
        self.hub.ready().await?;
        self.wanted.all().await
    }

    /// Whether `id` may still be deleted for its age: the user may have chosen
    /// otherwise, or begun to need it, since the engine last asked.
    async fn may_go(&self, id: &str) -> Result<bool> {
        let wish = read(&self.config).map_err(anyhow::Error::msg)?;
        Ok(wish.keep_days > 0 && !self.wanted().await?.contains(id))
    }

    async fn delete(self: Arc<Self>, id: &str) -> Result<bool> {
        // Nothing may take it up between the check and the delete.
        let Some(_leaving) = self.wanted.holds.leave(id) else {
            return Ok(false);
        };
        let _fence = match &self.lineage {
            Some(lineage) => match lineage.manual_admission(&[id]) {
                Ok(fence) => Some(fence),
                // A launch or a replacement of it is under way.
                Err(_) => return Ok(false),
            },
            None => None,
        };
        let (keeper, session) = (self.clone(), id.to_owned());
        let may_go = Box::pin(async move { keeper.may_go(&session).await });
        Ok((self.expire)(id.to_owned(), may_go).await? == Expired::Deleted)
    }
}

struct Asked(Weak<Keeper>);

impl Asked {
    fn keeper(&self) -> Result<Arc<Keeper>> {
        self.0.upgrade().context("Workspacer is closing")
    }
}

impl Host for Asked {
    fn wish(&self) -> Result<Policy, String> {
        let keeper = self.keeper().map_err(|error| error.to_string())?;
        read(&keeper.config).map(|keeping| policy(&keeping))
    }
    fn wanted(&self) -> BoxFuture<'_, Result<HashSet<String>>> {
        Box::pin(async move { self.keeper()?.wanted().await })
    }
    fn delete<'a>(&'a self, session: &'a str) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move { self.keeper()?.delete(session).await })
    }
}

/// `chats.retentionPreview`, and what `chats.setRetention` chooses: both days
/// must be given, so that what is left out is never taken as chosen.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Choice {
    keep_days: u32,
    tool_output_days: u32,
    backup_folder: String,
}

/// `chats.setRetention`: with how much the user was told would go.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Change {
    keep_days: u32,
    tool_output_days: u32,
    backup_folder: String,
    chats: u64,
    tool_outputs: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Folder {
    folder: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    path: String,
}

fn section(keeping: &Keeping) -> Value {
    json!({
        "keepDays": keeping.keep_days,
        "toolOutputDays": keeping.tool_output_days,
        "backupFolder": keeping.backup_folder,
    })
}

/// What the engine goes by, as its `status` says.
fn in_force(status: &Value) -> Option<Keeping> {
    let policy = status["policy"].as_object()?;
    let days = |key: &str| {
        let days = policy.get(key).and_then(Value::as_u64).unwrap_or(0);
        u32::try_from(days).unwrap_or(0)
    };
    Some(Keeping {
        keep_days: days("keep_days"),
        tool_output_days: days("tool_output_days"),
        backup_folder: policy
            .get("backup_to")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    })
}

fn chosen(keep_days: u32, tool_output_days: u32, backup_folder: String) -> Result<Keeping> {
    let keeping = Keeping {
        keep_days,
        tool_output_days,
        backup_folder,
    };
    chat_keeping::parse(&section(&keeping)).map_err(anyhow::Error::msg)
}

/// Asks the engine: method, path and payload.
type Ask = Box<
    dyn Fn(&'static str, &'static str, Option<Value>) -> BoxFuture<'static, Result<Value>>
        + Send
        + Sync,
>;

struct Service {
    engine: Ask,
    keeper: Arc<Keeper>,
    changing: tokio::sync::Mutex<()>,
    notes: notes::Notes,
}

impl Service {
    async fn ask(
        &self,
        method: &'static str,
        path: &'static str,
        payload: Option<Value>,
    ) -> Result<Value> {
        (self.engine)(method, path, payload).await
    }

    fn reply(&self, status: &Value) -> Value {
        let wish = read(&self.keeper.config);
        let now = chrono::Utc::now().timestamp_millis();
        let broken = wish.as_ref().err().map(String::as_str);
        let mut summary = words::summary(status, broken, now);
        if let (Some(lines), Some(line)) = (summary.as_array_mut(), self.notes.told()) {
            lines.push(line);
        }
        // What is in effect, when the settings cannot be read.
        let mut reply = section(&wish.unwrap_or_else(|_| in_force(status).unwrap_or_default()));
        let held = &status["held"];
        reply["unconfirmed"] = json!(status["unconfirmed"] == true);
        reply["held"] = match held.is_null() {
            true => Value::Null,
            false => json!({"chats": held["chats"], "toolOutputs": held["tool_outputs"]}),
        };
        reply["going"] = json!(!status["work"].is_null() || self.notes.at_work());
        reply["summary"] = summary;
        reply
    }

    async fn state(&self) -> Result<Value> {
        // The settings are told also when the engine has nothing to say.
        Ok(match self.ask("GET", "/chats/retention", None).await {
            Ok(status) => self.reply(&status),
            Err(error) => self.reply(&json!({
                "problem": format!("What became of old chats cannot be told now: {error:#}"),
            })),
        })
    }

    /// Whether `keeping` lets go of anything that stays by what holds now, or
    /// would without a backup; also when that is not known. What is held back
    /// goes once the user confirms anything.
    async fn is_less(&self, keeping: &Keeping) -> bool {
        let Ok(status) = self.ask("GET", "/chats/retention", None).await else {
            return true;
        };
        let Some(now) = in_force(&status).filter(|_| status["held"].is_null()) else {
            return true;
        };
        let shorter = |new: u32, now: u32| new > 0 && (now == 0 || new < now);
        shorter(keeping.keep_days, now.keep_days)
            || shorter(keeping.tool_output_days, now.tool_output_days)
            || keeping.keep_days > 0
                && keeping.backup_folder.is_empty()
                && !now.backup_folder.is_empty()
    }

    async fn preview(&self, keeping: &Keeping) -> Result<Value> {
        let found = self
            .ask(
                "POST",
                "/chats/retention/preview",
                Some(json!(policy(keeping))),
            )
            .await?;
        Ok(json!({
            "chats": found["chats"].as_u64().context("the chats could not be counted")?,
            "toolOutputs": found["tool_outputs"]
                .as_u64()
                .context("the chats could not be counted")?,
            "saved": found["saved"],
        }))
    }

    async fn change(&self, keeping: Keeping, chats: u64, tool_outputs: u64) -> Result<Value> {
        let _one = self.changing.lock().await;
        let (config, folder) = (self.keeper.config.clone(), keeping.backup_folder.clone());
        // One that is not there just now keeps nobody from changing the rest.
        // A network folder may take its time to answer.
        tokio::task::spawn_blocking(move || {
            let is_new = read(&config).map_or(true, |now| now.backup_folder != folder);
            ensure!(
                folder.is_empty() || !is_new || Path::new(&folder).is_dir(),
                "There is no folder {folder}. Nothing was changed."
            );
            Ok(())
        })
        .await??;
        let confirmed = self.is_less(&keeping).await;
        if confirmed {
            let found = self.preview(&keeping).await?;
            let (now, trimmed) = (
                found["chats"].as_u64().unwrap_or(u64::MAX),
                found["toolOutputs"].as_u64().unwrap_or(u64::MAX),
            );
            if now > chats || trimmed > tool_outputs {
                bail!(
                    "More would be removed now than you were shown: {}. Nothing was changed; look at it again and confirm.",
                    words::both(now, trimmed)
                );
            }
        }
        let (config, wish) = (self.keeper.config.clone(), keeping.clone());
        tokio::task::spawn_blocking(move || {
            config.save(json!({"chats": section(&wish)}), true)?;
            // `save` also answers when it could not write.
            ensure!(
                read(&config).as_ref() == Ok(&wish),
                "The settings could not be saved, so nothing was changed."
            );
            Ok(())
        })
        .await??;
        let mut agreed = json!(policy(&keeping));
        // What is held back meanwhile was not shown to anybody.
        agreed["confirmed"] = json!(confirmed);
        let status = (self.ask("POST", "/chats/retention", Some(agreed))).await;
        let status = status.context("The settings are saved but not in effect yet")?;
        Ok(self.reply(&status))
    }

    async fn backup(&self, folder: &str) -> Result<Value> {
        ensure!(
            Path::new(folder).is_absolute(),
            "Choose the folder that the backup is written to."
        );
        let asked = Some(json!({"folder": folder}));
        let status = self.ask("POST", "/chats/backup", asked).await?;
        self.notes.back_up(folder.into()).await?;
        Ok(self.reply(&status))
    }

    async fn import(&self, path: &str) -> Result<Value> {
        ensure!(
            Path::new(path).is_absolute(),
            "Choose the backup file to import."
        );
        if self.notes.import(path.into()).await? {
            return self.state().await;
        }
        let asked = Some(json!({"path": path}));
        Ok(self.reply(&self.ask("POST", "/chats/backup/import", asked).await?))
    }
}

/// The user, on this machine's own hub. The bus lets nobody but the server's
/// owner get here; a linked hub, a plugin and a job are refused once more.
fn in_person(caller: &Caller) -> Result<()> {
    ensure!(
        caller.authenticated_host
            && caller.scope == "operator"
            && !caller.federated
            && !caller.hub_service
            && caller.plugin_id.is_empty(),
        "Only the owner of this computer can decide how long its chats are kept."
    );
    Ok(())
}

fn route<P, F, Fut>(
    registrar: &mut crate::Registrar,
    method: &'static str,
    service: &Arc<Service>,
    handler: F,
) where
    P: serde::de::DeserializeOwned + Send + 'static,
    F: Fn(Arc<Service>, P) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value>> + Send + 'static,
{
    let service = service.clone();
    registrar.typed(method, move |caller, params: P| {
        let allowed = in_person(&caller);
        let answer = allowed.map(|()| handler(service.clone(), params));
        async move { answer?.await }
    });
}

/// Registers `chats.*` and lets the engine ask this hub, on one with settings
/// and an engine of its own. `expire` is [`super::live_controls`]' delete.
pub(super) fn install(registrar: &mut crate::Registrar, services: &Services, expire: Expire) {
    let (Some(engine), Some(config)) = (services.host.engine.clone(), services.config.clone())
    else {
        return;
    };
    let mut folders: Vec<PathBuf> = services.host.config_dir.clone().into_iter().collect();
    let app = super::kept_sessions::settings_path();
    folders.extend(app.and_then(|path| Some(path.parent()?.to_owned())));
    folders.dedup();
    services
        .wanted
        .add("the unsent messages", move || drafts::sessions(&folders));
    let keeper = Arc::new(Keeper {
        hub: services.handle.clone(),
        config,
        wanted: services.wanted.clone(),
        lineage: services.fleet_hooks.lineage(),
        expire,
    });
    if let Err(error) = engine.set_retention_host(Arc::new(Asked(Arc::downgrade(&keeper)))) {
        eprintln!("old chats are not removed: {error:#}");
    }
    let service = Arc::new(Service {
        engine: Box::new(move |method, path, payload| {
            let engine = engine.clone();
            Box::pin(async move { request(&engine, method, path, payload).await })
        }),
        keeper,
        changing: Default::default(),
        notes: notes::Notes::new(services.memory.as_ref().map(|memory| memory.db().clone())),
    });
    route(
        registrar,
        methods::CHATS_RETENTION,
        &service,
        |s, _: Option<Value>| async move { s.state().await },
    );
    route(
        registrar,
        methods::CHATS_RETENTION_PREVIEW,
        &service,
        |s, p: Choice| async move {
            let keeping = chosen(p.keep_days, p.tool_output_days, p.backup_folder)?;
            s.preview(&keeping).await
        },
    );
    route(
        registrar,
        methods::CHATS_SET_RETENTION,
        &service,
        |s, p: Change| async move {
            let keeping = chosen(p.keep_days, p.tool_output_days, p.backup_folder)?;
            // To its end, also when the client hangs up halfway.
            tokio::spawn(async move { s.change(keeping, p.chats, p.tool_outputs).await }).await?
        },
    );
    route(
        registrar,
        methods::CHATS_BACKUP,
        &service,
        |s, p: Folder| async move { s.backup(&p.folder).await },
    );
    route(
        registrar,
        methods::CHATS_IMPORT_BACKUP,
        &service,
        |s, p: File| async move { s.import(&p.path).await },
    );
}

#[cfg(test)]
mod tests;
