//! `boards.*` on the bus.
use super::{
    Boards, check,
    design::{Change, Own},
    page,
    store::{self, New, Shot},
};
use crate::{
    Caller, Registrar,
    runtime::params::parse,
    services::{sessions::chat_items, workspace::tickets::write::owner},
};
use anyhow::{Context as _, Result, anyhow, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::Path,
    sync::Arc,
};
use workspacer_kernel::methods;

/// Register a method; its work reads and writes files, off the runtime.
#[track_caller]
fn on<P: DeserializeOwned + Send + 'static>(
    registrar: &mut Registrar,
    method: &'static str,
    boards: &Arc<Boards>,
    who: fn(&Caller, &Value, &str) -> Result<String>,
    work: fn(&Boards, &str, P) -> Result<Value>,
) {
    let boards = boards.clone();
    registrar.handler(method, move |caller, params: Value| {
        let boards = boards.clone();
        async move {
            let who = who(&caller, &params, method)?;
            let params = parse::<P>(params).map_err(|error| anyhow!("{method}: {error}"))?;
            tokio::task::spawn_blocking(move || work(&boards, &who, params)).await?
        }
    });
}

/// An agent's call: its Session is the one its token names
/// (`admission::sanitize`), never a parameter of its own.
fn session(caller: &Caller, params: &Value, method: &str) -> Result<String> {
    let claimed = params["callerSessionId"].as_str().map(str::trim);
    match claimed.filter(|id| !id.is_empty()) {
        Some(id) if !caller.federated && caller.plugin_id.is_empty() => Ok(id.to_owned()),
        _ => bail!("{method}: only an agent's own session can do this"),
    }
}
fn user(caller: &Caller, _: &Value, method: &str) -> Result<String> {
    owner(caller, method).map(|()| String::new())
}

/// A file the agent names, whole. It is the agent's own user's to read.
fn file(path: &str, limit: usize) -> Result<Vec<u8>> {
    let given = Path::new(path.trim());
    if !given.is_absolute() {
        bail!("Give the file's whole path, not {path:?}.");
    }
    let real = given
        .canonicalize()
        .with_context(|| format!("{path} cannot be read"))?;
    // Before it is opened: opening a named pipe waits for its other end.
    if !real.metadata()?.is_file() {
        bail!("{path} is not a file.");
    }
    let file = std::fs::File::open(&real).with_context(|| format!("{path} cannot be read"))?;
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        bail!("{path} is over {} MB.", limit >> 20);
    }
    Ok(bytes)
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct AddPicture {
    path: Option<String>,
    /// Base64: a screenshot, from the facade.
    data: Option<String>,
    caption: String,
    section: String,
}

fn add(boards: &Boards, session: &str, p: AddPicture) -> Result<Value> {
    let bytes = match (&p.path, &p.data) {
        (Some(path), None) => file(path, store::PICTURE)?,
        (None, Some(data)) if data.len() <= store::PICTURE / 3 * 4 + 4 => BASE64
            .decode(data)
            .map_err(|_| anyhow!("the picture is damaged"))?,
        (None, Some(_)) => bail!("That picture is too large."),
        _ => bail!("Give one of path or data."),
    };
    let shot = boards.store.add(session, &bytes, &p.caption, &p.section)?;
    Ok(json!({
        "name": shot.name, "width": shot.width, "height": shot.height,
        "waiting": boards.store.waiting(session).len(),
        "rules": boards.rules_unheard(session),
    }))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Publish {
    title: String,
    kind: String,
    summary: Option<String>,
    html: Option<String>,
    path: Option<String>,
    id: Option<String>,
}

fn publish(boards: &Boards, session: &str, p: Publish) -> Result<Value> {
    let title = store::line(&p.title, 120);
    if title.is_empty() {
        bail!("Give it a title: what the page is about, in a few words.");
    }
    if check::label(&p.kind).is_none() {
        let kinds: Vec<_> = check::KINDS.iter().map(|(id, _)| *id).collect();
        bail!("kind is one of {}.", kinds.join(", "));
    }
    let id = p.id.filter(|id| !id.trim().is_empty());
    let before = id.as_deref().map(|id| boards.store.get(id)).transpose()?;
    // The pictures it may show: those waiting, then those it has.
    let waiting = boards.store.waiting(session);
    let had = before.map(|a| a.pictures).unwrap_or_default();
    let known: BTreeMap<&str, &Shot> = had
        .iter()
        .chain(&waiting)
        .map(|shot| (shot.name.as_str(), shot))
        .collect();
    let mut notes = Vec::new();
    let (content, pictures) = match (p.html, p.path) {
        (Some(_), Some(_)) => bail!("Give html or path, not both."),
        (None, None) if p.kind == "screenshots" => {
            if waiting.is_empty() {
                bail!("No pictures are waiting. Add each with board_image first.");
            }
            (page::pictures(&waiting), waiting.clone())
        }
        (html, path) => {
            let html = match path {
                Some(path) => String::from_utf8(file(&path, store::CONTENT)?)
                    .map_err(|_| anyhow!("{path} is not text."))?,
                None => html.unwrap_or_default(),
            };
            if html.len() > store::CONTENT {
                bail!("The content is over {} MB.", store::CONTENT >> 20);
            }
            let names: BTreeSet<String> = known.keys().map(|name| name.to_string()).collect();
            notes = check::content(&p.kind, &html, &names)?;
            // Wherever it is named: a script may show it too.
            let shown: Vec<Shot> = known
                .values()
                .filter(|shot| html.contains(&shot.name))
                .map(|shot| (*shot).clone())
                .collect();
            let unused: Vec<_> = waiting
                .iter()
                .filter(|shot| !html.contains(&shot.name))
                .map(|shot| shot.name.as_str())
                .collect();
            if !unused.is_empty() {
                notes.push(format!("Added but not on the page: {}.", unused.join(", ")));
            }
            (html, shown)
        }
    };
    let (agent, project) = boards.maker(session);
    let board = boards.store.publish(New {
        id,
        title,
        kind: p.kind,
        summary: p.summary.map(|text| store::line(&text, 400)),
        session_id: session.to_owned(),
        content,
        pictures,
        agent,
        project,
    })?;
    let revision = board.revision.into();
    let item = chat_items::board(&board.id, &board.title, &board.summary, revision);
    boards.chat.put(session, item);
    Ok(json!({
        "id": board.id, "title": board.title, "kind": board.kind,
        "revision": board.revision, "url": boards.url(&board.id)?, "notes": notes,
        "rules": boards.rules_unheard(session),
    }))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Wanted {
    id: Option<String>,
}

fn read(boards: &Boards, session: &str, p: Wanted) -> Result<Value> {
    let Some(id) = p.id.filter(|id| !id.trim().is_empty()) else {
        boards.rules_unheard(session);
        let all = boards.store.list();
        let shown: Vec<_> = all
            .iter()
            .take(30)
            .map(|a| json!({"id": a.id, "title": a.title, "kind": a.kind, "updatedAt": a.updated_at}))
            .collect();
        return Ok(json!({
            "boards": shown, "total": all.len(), "rules": boards.design.rules(),
            "rulesPath": boards.design.path(Own::Rules), "cssPath": boards.design.path(Own::Css),
        }));
    };
    let board = boards.store.get(&id)?;
    let mut value = serde_json::to_value(&board)?;
    value["url"] = json!(boards.url(&id)?);
    value["html"] = json!(boards.store.content(&id)?);
    Ok(value)
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Show {
    id: Option<String>,
    page: Option<String>,
}

fn show(boards: &Boards, _: &str, p: Show) -> Result<Value> {
    let path = match (p.id, p.page.as_deref()) {
        // Of one that went, the page says so.
        (Some(id), None) if boards.store.gone(&id).is_some() => id,
        (Some(id), None) => boards.store.get(&id)?.id,
        (None, Some("all")) => boards.store.server().key,
        (None, Some("design")) => format!("{}/design", boards.store.server().key),
        _ => bail!("give an id, or page: all or design"),
    };
    Ok(json!({"url": boards.url(&path)?}))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Look {
    #[serde(flatten)]
    change: Change,
    edit: Option<Own>,
}

fn look(boards: &Boards, _: &str, p: Look) -> Result<Value> {
    let design = boards.design.change(p.change)?;
    let path = p.edit.map(|own| boards.design.edit(own)).transpose()?;
    Ok(json!({
        "font": design.font, "width": design.width, "spacing": design.spacing,
        "keepFor": design.keep_for, "path": path,
    }))
}

pub(super) fn install(registrar: &mut Registrar, boards: &Arc<Boards>) {
    on(registrar, methods::BOARDS_ADD_IMAGE, boards, session, add);
    on(registrar, methods::BOARDS_PUBLISH, boards, session, publish);
    on(registrar, methods::BOARDS_READ, boards, session, read);
    on(registrar, methods::BOARDS_OPEN, boards, user, show);
    on(registrar, methods::BOARDS_DESIGN, boards, user, look);
}

#[cfg(test)]
mod tests {
    use crate::services::sessions::chat_items::ChatItems;
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn each_revision_is_in_its_makers_chat() {
        let folder = tempfile::tempdir().unwrap();
        let mut host = crate::Options::default();
        host.data_dir = Some(folder.path().into());
        let (chat, mut kept) = ChatItems::kept(None, None);
        let boards = super::super::open(&host, Arc::new(|_| None), chat).unwrap();
        boards
            .address
            .set("127.0.0.1:1".parse().unwrap())
            .expect("it has no address yet");
        let publish = |page: serde_json::Value| {
            super::publish(&boards, "s", serde_json::from_value(page).unwrap())
        };
        let page = |id: Option<&str>| {
            json!({"id": id, "title": "Load test", "kind": "report",
                "summary": "p95 by route", "html": "<p>Fast.</p>"})
        };
        assert!(publish(json!({"title": "No kind"})).is_err());
        assert!(kept.try_recv().is_err(), "nothing was published");
        let made = publish(page(None)).unwrap();
        let id = made["id"].as_str().unwrap();
        publish(page(Some(id))).unwrap();
        for revision in [1, 2] {
            let (session, item) = kept.try_recv().unwrap();
            assert_eq!(session, "s");
            assert_eq!(item["id"], id);
            assert_eq!(item["revision"], revision);
            assert_eq!(item["title"], "Load test");
            assert_eq!(item["summary"], "p95 by route");
            assert_eq!(item["link"], json!({"open": "board", "target": id}));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_named_pipe_is_refused_before_it_is_opened() {
        let folder = tempfile::tempdir().unwrap();
        let pipe = folder.path().join("pipe");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        let error = super::file(pipe.to_str().unwrap(), 10).unwrap_err();
        assert!(error.to_string().contains("not a file"), "{error}");
    }
}
