//! Durable manager lineage and the fences that handoffs recorded by earlier
//! builds left behind. No bus method starts a replacement any more (the desktop
//! handoff board was dropped); startup settles any operation an older build
//! left unfinished, and an unacknowledged send is never replayed.
use crate::services::fleet::task_store::{TaskStore, text};
use crate::services::sessions::row::SessionRow;
pub mod messages;
use anyhow::{Context, Result, bail};
pub use messages::{BeginDelivery, MessageTracker, SendOutcome};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex},
};
use workspacer_kernel::SessionId;
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Journal {
    pub version: u32,
    pub operations: Vec<Value>,
    pub launches: BTreeMap<SessionId, Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pending_metadata: BTreeMap<SessionId, Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pending_signatures: BTreeMap<SessionId, String>,
}
impl Default for Journal {
    fn default() -> Self {
        Self {
            version: 1,
            operations: vec![],
            launches: BTreeMap::new(),
            pending_metadata: BTreeMap::new(),
            pending_signatures: BTreeMap::new(),
        }
    }
}
pub struct ReplacementState {
    path: PathBuf,
    data: Mutex<Journal>,
    active: Mutex<BTreeMap<SessionId, usize>>,
    manual: Mutex<BTreeSet<SessionId>>,
}
/// A metadata row's session, as the row carries it.
fn session_of(row: &Value) -> Option<&str> {
    SessionRow::new(row).id_wire()
}
pub fn metadata_only(value: &Value) -> Value {
    let mut out = json!({});
    for key in [
        "sessionId",
        "cwd",
        "label",
        "parentSessionId",
        "isWakeTarget",
        "provider",
        "transport",
        "settings",
        "resultSchema",
    ] {
        if let Some(value) = value.get(key) {
            out[key] = value.clone();
        }
    }
    out
}
fn related(data: &Journal, id: &str) -> Option<Value> {
    data.operations
        .iter()
        .rev()
        .find(|o| o["sourceSessionId"] == id || o["successorSessionId"] == id)
        .cloned()
}
fn held(data: &Journal, id: &str) -> Option<Value> {
    let o = related(data, id)?;
    if o["sourceSessionId"] == id && (o["committed"] == true || o["transferIntent"] == true) {
        return Some(o);
    }
    if o["successorSessionId"] == id && o["phase"] == "activating" && o["committed"] == true {
        return None;
    }
    if !matches!(text(&o["phase"]), "complete" | "failed" | "cancelled") {
        Some(o)
    } else {
        None
    }
}
fn metadata(data: &Journal, id: &str) -> Option<Value> {
    for op in data.operations.iter().rev() {
        if let Some(m) = op["metadata"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|m| session_of(m) == Some(id))
        {
            let mut m = m.clone();
            if m["parentSessionId"] == op["sourceSessionId"]
                && (op["committed"] == true || op["transferIntent"] == true)
            {
                m["parentSessionId"] = op["successorSessionId"].clone();
            }
            return Some(m);
        }
    }
    if let Some(m) = data.pending_metadata.get(id) {
        return Some(m.clone());
    }
    let launch = data.launches.get(id)?;
    let options = &launch["options"];
    if options["manager"] != true || text(&options["cwd"]).is_empty() {
        return None;
    }
    let mut m = json!({"sessionId":id,"cwd":options["cwd"],"isWakeTarget":true,"settings":{}});
    for key in ["parentSessionId", "label", "provider", "transport"] {
        if let Some(v) = options.get(key) {
            m[key] = v.clone();
        }
    }
    for key in ["model", "contextWindow", "effort", "permissionMode"] {
        if let Some(v) = options.get(key) {
            m["settings"][key] = v.clone();
        }
    }
    Some(m)
}
fn target(data: &Journal, parent: &str, manual: bool) -> Result<String> {
    let mut current = parent.to_string();
    let mut seen = BTreeSet::new();
    loop {
        if !seen.insert(current.clone()) {
            bail!("Replacement ownership routing contains a cycle");
        }
        let redirect = if manual {
            data.operations
                .iter()
                .rev()
                .find_map(|o| o["ownerRedirects"][&current].as_str().map(str::to_string))
        } else {
            None
        };
        let next = redirect.or_else(|| {
            data.operations
                .iter()
                .find(|o| o["sourceSessionId"] == current && o["committed"] == true)
                .and_then(|o| o["successorSessionId"].as_str())
                .map(str::to_string)
        });
        match next {
            Some(next) => current = next,
            None => return Ok(current),
        }
    }
}
/// Fleet's facts on a session row: lineage and launch settings a
/// replacement journal restores.
impl crate::services::sessions::snapshots::SnapshotEnricher for ReplacementState {
    fn enrich_snapshot(&self, mut row: Value) -> Value {
        // Replacement journals restore lineage and fill launch settings, but
        // their saved launch tuple must not roll back an acknowledged live
        // control.
        let controls: Vec<_> = ["model", "effort", "permissionMode"]
            .into_iter()
            .filter_map(|key| {
                row["settings"][key]
                    .as_str()
                    .map(|value| (key, value.to_owned()))
            })
            .collect();
        row = self.enrich(row);
        if !controls.is_empty() {
            if !row["settings"].is_object() {
                row["settings"] = serde_json::json!({});
            }
            for (key, value) in controls {
                row["settings"][key] = value.into();
            }
        }
        row
    }
}

impl ReplacementState {
    pub fn open(path: PathBuf) -> Result<Arc<Self>> {
        let data = read(&path)?;
        Ok(Arc::new(Self {
            path,
            data: Mutex::new(data),
            active: Mutex::new(BTreeMap::new()),
            manual: Mutex::new(BTreeSet::new()),
        }))
    }
    pub fn edit<T>(&self, change: impl FnOnce(&mut Journal) -> Result<T>) -> Result<T> {
        let mut current = self.data.lock().unwrap();
        std::fs::create_dir_all(
            self.path
                .parent()
                .context("journal needs parent directory")?,
        )?;
        let _lock =
            crate::auth::StoreLock::take(&PathBuf::from(format!("{}.rust", self.path.display())))?;
        let mut next = if !self.path.exists()
            && (!current.operations.is_empty()
                || !current.launches.is_empty()
                || !current.pending_metadata.is_empty())
        {
            // Losing the directory entry while this owner is live must not
            // erase its in-memory retirement/transfer authority on the next ACK.
            current.clone()
        } else {
            read(&self.path)?
        };
        let outcome: Result<T> = (|| {
            let result = change(&mut next)?;
            validate(&next)?;
            let value = serde_json::to_value(&next)?;
            if serde_json::to_vec(&value)?.len() > 8 * 1024 * 1024 {
                bail!("Replacement journal capacity reached; retained evidence was not discarded");
            }
            if !self.path.exists() || serde_json::to_value(&*current)? != value {
                crate::services::platform::atomic_json(&self.path, &value, true)?;
            }
            Ok(result)
        })();
        let result = outcome?;
        *current = next;
        Ok(result)
    }
    pub fn records(&self) -> Vec<Value> {
        self.data.lock().unwrap().operations.clone()
    }
    pub fn get(&self, id: &str) -> Result<Value> {
        self.data
            .lock()
            .unwrap()
            .operations
            .iter()
            .find(|o| o["operationId"] == id)
            .cloned()
            .context("Unknown manager replacement")
    }
    pub fn change<T>(&self, id: &str, change: impl FnOnce(&mut Value) -> Result<T>) -> Result<T> {
        self.edit(|data| {
            let op = data
                .operations
                .iter_mut()
                .find(|o| o["operationId"] == id)
                .context("Unknown manager replacement")?;
            let result = change(op)?;
            op["updatedAt"] = chrono::Utc::now().timestamp_millis().into();
            Ok(result)
        })
    }
    pub fn remember_launch(&self, id: &str, launch: Value) -> Result<()> {
        self.edit(|data| {
            if !data.launches.contains_key(id) && data.launches.len() >= 128 {
                bail!("Manager launch history capacity reached");
            }
            data.launches.insert(id.into(), launch);
            Ok(())
        })
    }
    pub fn remember_child(&self, m: Value) -> Result<()> {
        let m = metadata_only(&m);
        if text(&m["cwd"]).is_empty() {
            return Ok(());
        }
        self.edit(|data| {
            let parent = text(&m["parentSessionId"]);
            let op =
                related(data, SessionRow::new(&m).id_str())
                    .or_else(|| related(data, parent))
                    .or_else(|| {
                        data.operations
                            .iter()
                            .rev()
                            .find(|o| {
                                o["metadata"]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .any(|row| session_of(row) == session_of(&m))
                            })
                            .cloned()
                    })
                    .or_else(|| {
                        data.operations
                            .iter()
                            .rev()
                            .find(|o| {
                                o["metadata"].as_array().into_iter().flatten().any(|m| {
                                    session_of(m) == Some(parent) && m["isWakeTarget"] == true
                                })
                            })
                            .cloned()
                    });
            let known = data
                .launches
                .get(parent)
                .is_some_and(|l| l["options"]["manager"] == true)
                || data
                    .pending_metadata
                    .get(parent)
                    .is_some_and(|m| m["isWakeTarget"] == true);
            if op.is_none()
                && m["isWakeTarget"] != true
                && !known
                && !data
                    .pending_metadata
                    .contains_key(SessionRow::new(&m).id_str())
            {
                return Ok(());
            }
            if let Some(op) = op {
                let record = data
                    .operations
                    .iter_mut()
                    .find(|r| r["operationId"] == op["operationId"])
                    .unwrap();
                let rows = record["metadata"].as_array_mut().unwrap();
                if let Some(row) = rows.iter_mut().find(|r| session_of(r) == session_of(&m)) {
                    *row = m;
                } else {
                    rows.push(m);
                }
            } else {
                data.pending_metadata
                    .insert(SessionRow::new(&m).id_str().into(), m);
            }
            Ok(())
        })
    }
    pub fn forget_unclaimed_metadata(&self, id: &str) -> Result<()> {
        self.edit(|data| {
            data.pending_metadata.remove(id);
            Ok(())
        })
    }
    /// `id` was deleted from History: drop how it was launched. Whether that
    /// was kept. An operation it took part in keeps its own record.
    pub fn forget(&self, id: &str) -> Result<bool> {
        let kept = |data: &Journal| {
            data.launches.contains_key(id)
                || data.pending_metadata.contains_key(id)
                || data.pending_signatures.contains_key(id)
        };
        if !kept(&self.data.lock().unwrap()) {
            return Ok(false);
        }
        self.edit(|data| {
            data.launches.remove(id);
            data.pending_metadata.remove(id);
            data.pending_signatures.remove(id);
            Ok(())
        })?;
        Ok(true)
    }
    /// The sessions that a launch or a replacement needs now: one under way,
    /// or one whose messages are not delivered yet. Not what
    /// [`Self::manual_admission`] fences: a delete for age does that itself
    /// and asks here after, and nobody else gets a second fence.
    pub(crate) fn taking_part(&self) -> BTreeSet<String> {
        let mut ids: BTreeSet<String> = {
            let active = self.active.lock().unwrap();
            let manual = self.manual.lock().unwrap();
            let active = active
                .iter()
                .filter(|(id, count)| **count > 0 && !manual.contains(*id));
            active.map(|(id, _)| id.to_string()).collect()
        };
        let data = self.data.lock().unwrap();
        for op in &data.operations {
            let over = matches!(text(&op["phase"]), "complete" | "failed" | "cancelled")
                && !op["deliveries"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|d| matches!(text(&d["status"]), "pending" | "sending" | "uncertain"));
            if !over {
                ids.extend(
                    ["sourceSessionId", "successorSessionId"]
                        .iter()
                        .filter_map(|key| op[key].as_str().map(str::to_owned)),
                );
            }
        }
        ids
    }
    pub fn metadata(&self, id: &str) -> Option<Value> {
        metadata(&self.data.lock().unwrap(), id)
    }
    pub fn enrich(&self, mut snapshot: Value) -> Value {
        let view = SessionRow::new(&snapshot);
        if view.is_remote() {
            return snapshot;
        }
        let id = view.id_str();
        if let Some(metadata) = self.metadata(id) {
            for key in [
                "label",
                "parentSessionId",
                "isWakeTarget",
                "settings",
                "resultSchema",
            ] {
                if let Some(value) = metadata.get(key) {
                    snapshot[key] = value.clone();
                }
            }
            for key in ["cwd", "provider", "transport"] {
                if snapshot.get(key).is_none_or(Value::is_null)
                    && let Some(value) = metadata.get(key)
                {
                    snapshot[key] = value.clone();
                }
            }
        }
        snapshot
    }
    pub fn related(&self, id: &str) -> Option<Value> {
        related(&self.data.lock().unwrap(), id)
    }
    pub fn held(&self, id: &str) -> Option<Value> {
        held(&self.data.lock().unwrap(), id)
    }
    pub fn parked_successor(&self, id: &str) -> bool {
        self.related(id)
            .is_some_and(|o| o["successorSessionId"] == id && o["committed"] != true)
    }
    pub fn assert_available(&self, id: &str) -> Result<()> {
        if self.manual.lock().unwrap().contains(id) {
            bail!("Session {id} is fenced by a host ownership/close operation");
        }
        if let Some(op) = self.held(id) {
            bail!(
                "Manager {id} fenced by replacement {}; inspect handoff status",
                text(&op["operationId"])
            );
        }
        Ok(())
    }
    pub fn assert_resume(&self, id: &str) -> Result<()> {
        if let Some(op) = self.related(id) {
            let primary = op["successorSessionId"] == id
                && op["committed"] == true
                && op["phase"] == "complete"
                || op["sourceSessionId"] == id
                    && op["transferIntent"] != true
                    && matches!(text(&op["phase"]), "failed" | "cancelled");
            if !primary {
                bail!("Retired or incomplete manager handoff cannot resume stale context");
            }
        }
        Ok(())
    }
    pub fn admit(self: &Arc<Self>, ids: &[&str]) -> Result<AdmissionGuard> {
        let ids: BTreeSet<SessionId> = ids
            .iter()
            .filter(|s| !s.is_empty())
            .map(|s| SessionId::from(*s))
            .collect();
        let mut active = self.active.lock().unwrap();
        for id in &ids {
            self.assert_available(id.as_str())?;
        }
        for id in &ids {
            *active.entry(id.clone()).or_default() += 1;
        }
        Ok(AdmissionGuard {
            state: self.clone(),
            ids,
            manual: false,
        })
    }
    /// Check existing launches and fence new ones under the SAME activity lock.
    /// The owned guard may cross await points; journal attribution edits remain
    /// allowed while it is held so manual ownership can converge durably.
    pub fn manual_admission(self: &Arc<Self>, ids: &[&str]) -> Result<AdmissionGuard> {
        let ids: BTreeSet<SessionId> = ids
            .iter()
            .filter(|s| !s.is_empty())
            .map(|s| SessionId::from(*s))
            .collect();
        let mut active = self.active.lock().unwrap();
        for id in &ids {
            self.assert_available(id.as_str())?;
            if active.get(id).copied().unwrap_or(0) > 0 {
                bail!("Session {id} has an admitted launch/ownership operation in progress");
            }
        }
        let mut manual = self.manual.lock().unwrap();
        for id in &ids {
            manual.insert(id.clone());
            active.insert(id.clone(), 1);
        }
        Ok(AdmissionGuard {
            state: self.clone(),
            ids,
            manual: true,
        })
    }
    pub fn active_count(&self, id: &str) -> usize {
        self.active.lock().unwrap().get(id).copied().unwrap_or(0)
    }
    pub fn hold_message(
        &self,
        id: &str,
        message: &str,
        signatures: &[(String, String)],
    ) -> Result<bool> {
        self.edit(|data|{
        let op=held(data,id).or_else(||related(data,id).filter(|o|o["phase"]=="activating"));let Some(op)=op else{return Ok(false);};if op["sourceSessionId"]==id&&op["phase"]=="complete"{bail!("Manager retired; send to successor {}",text(&op["successorSessionId"]));}
        let op=data.operations.iter_mut().find(|o|o["operationId"]==op["operationId"]).unwrap();if op["deliveries"].as_array().unwrap().len()>=256{bail!("Handoff message capacity reached; message was not accepted");}
        op["deliveries"].as_array_mut().unwrap().push(json!({"id":uuid::Uuid::new_v4().to_string(),"kind":"message","text":message,"status":"pending"}));
        for(worker,signature)in signatures{op["signatures"][worker]=signature.clone().into();}op["updatedAt"]=chrono::Utc::now().timestamp_millis().into();Ok(true)
    })
    }
    pub fn record_finish(
        &self,
        parent: &str,
        worker: &str,
        reply: &str,
        stopped: bool,
    ) -> Result<()> {
        self.edit(|data| {
            if let Some(op) = held(data, parent)
                .or_else(|| related(data, parent).filter(|o| o["phase"] == "activating"))
            {
                let current = data
                    .operations
                    .iter_mut()
                    .find(|o| o["operationId"] == op["operationId"])
                    .unwrap();
                current["finishes"][worker] = json!({"reply":reply,"stopped":stopped});
            }
            Ok(())
        })
    }
    pub fn signature(&self, worker: &str) -> Option<String> {
        let data = self.data.lock().unwrap();
        data.operations
            .iter()
            .rev()
            .find_map(|o| o["signatures"][worker].as_str().map(str::to_string))
            .or_else(|| data.pending_signatures.get(worker).cloned())
    }
    pub fn record_signature(&self, worker: &str, signature: &str) -> Result<()> {
        self.record_signature_for(worker, signature, None)
            .map(|_| ())
    }
    /// A send acknowledgement may only clear the exact finish it carried. A
    /// newer reply arriving during I/O remains durable for the next delivery.
    pub fn record_signature_for(
        &self,
        worker: &str,
        signature: &str,
        expected_reply: Option<&str>,
    ) -> Result<bool> {
        self.edit(|data| {
            let mut cleared = false;
            if let Some(op) = data.operations.iter_mut().rev().find(|o| {
                o["workerIds"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|w| w == worker)
                    || o["metadata"].as_array().unwrap().iter().any(|m| {
                        session_of(m) == Some(worker) && !text(&m["parentSessionId"]).is_empty()
                    })
            }) {
                op["signatures"][worker] = signature.into();
                if expected_reply.is_some_and(|reply| op["finishes"][worker]["reply"] == reply) {
                    op["finishes"].as_object_mut().unwrap().remove(worker);
                    cleared = true;
                }
                data.pending_signatures.remove(worker);
            } else {
                data.pending_signatures
                    .insert(worker.into(), signature.into());
            }
            Ok(cleared)
        })
    }
    pub fn record_signature_for_finish(
        &self,
        worker: &str,
        signature: &str,
        expected_reply: &str,
        expected_stopped: bool,
    ) -> Result<bool> {
        self.edit(|data| {
            let mut cleared = false;
            if let Some(op) = data.operations.iter_mut().rev().find(|o| {
                o["workerIds"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|w| w == worker)
                    || o["metadata"].as_array().unwrap().iter().any(|m| {
                        session_of(m) == Some(worker) && !text(&m["parentSessionId"]).is_empty()
                    })
            }) {
                op["signatures"][worker] = signature.into();
                if op["finishes"][worker]["reply"] == expected_reply
                    && op["finishes"][worker]["stopped"] == expected_stopped
                {
                    op["finishes"].as_object_mut().unwrap().remove(worker);
                    cleared = true;
                }
                data.pending_signatures.remove(worker);
            } else {
                data.pending_signatures
                    .insert(worker.into(), signature.into());
            }
            Ok(cleared)
        })
    }
    pub fn wake_target(&self, parent: &str) -> Result<String> {
        target(&self.data.lock().unwrap(), parent, true)
    }
    pub fn automatic_wake_target(&self, parent: &str) -> Result<String> {
        target(&self.data.lock().unwrap(), parent, false)
    }
    pub fn worker_wake_target(&self, parent: &str, worker: &str) -> Result<String> {
        let data = self.data.lock().unwrap();
        let owner = metadata(&data, worker)
            .and_then(|m| m["parentSessionId"].as_str().map(str::to_string))
            .unwrap_or(parent.into());
        target(&data, &owner, false)
    }
    pub fn note_manual_reparent(
        &self,
        old: &str,
        new: &str,
        workers: &[String],
        destination: Value,
    ) -> Result<()> {
        self.edit(|data| {
            let mut workers: BTreeSet<_> = workers.iter().cloned().collect();
            for op in &data.operations {
                for m in op["metadata"].as_array().unwrap() {
                    if session_of(m) != Some(new)
                        && metadata(data, SessionRow::new(m).id_str())
                            .is_some_and(|m| m["parentSessionId"] == old)
                    {
                        workers.insert(SessionRow::new(m).id_str().into());
                    }
                }
            }
            let pending = data
                .pending_metadata
                .values()
                .any(|m| m["parentSessionId"] == old);
            if pending {
                for m in data.pending_metadata.values_mut() {
                    if m["parentSessionId"] == old && session_of(m) != Some(new) {
                        m["parentSessionId"] = new.into();
                    }
                }
                data.pending_metadata
                    .insert(new.into(), destination.clone());
            }
            for op in &mut data.operations {
                if let Some(r) = op["ownerRedirects"].as_object_mut() {
                    r.remove(new);
                }
                let affected = op["sourceSessionId"] == old
                    || op["successorSessionId"] == old
                    || op["metadata"].as_array().unwrap().iter().any(|m| {
                        workers.contains(SessionRow::new(m).id_str())
                            || m["isWakeTarget"] == true && session_of(m) == Some(old)
                    });
                if !affected {
                    continue;
                }
                let rows = op["metadata"].as_array_mut().unwrap();
                for m in rows.iter_mut() {
                    if workers.contains(SessionRow::new(m).id_str()) {
                        m["parentSessionId"] = new.into();
                    }
                }
                if !rows.iter().any(|m| session_of(m) == Some(new)) {
                    rows.push(destination.clone());
                }
                if !op["ownerRedirects"].is_object() {
                    op["ownerRedirects"] = json!({});
                }
                op["ownerRedirects"][old] = new.into();
            }
            Ok(())
        })
    }
    /// Settle every handoff an earlier build left unfinished. Only the dropped
    /// desktop board could bind, cancel or resolve one, so an open operation
    /// would otherwise fence its managers for good. No session is contacted
    /// and nothing is replayed:
    ///
    /// - once task ownership moved (committed, or the task transfer was
    ///   recorded or can still be completed), the successor is the manager and
    ///   the predecessor stays retired;
    /// - otherwise the handoff is cancelled and the source keeps its fleet.
    ///
    /// Sends that were in flight become `uncertain`, and messages held for the
    /// handoff stay in the journal undelivered. A transfer the task store
    /// refuses stays fenced as `recovery-required` and is retried next start.
    pub fn settle_abandoned(&self, tasks: &TaskStore) -> Result<()> {
        for op in self.records() {
            if matches!(text(&op["phase"]), "complete" | "failed" | "cancelled") {
                continue;
            }
            let id = text(&op["operationId"]);
            let source = text(&op["sourceSessionId"]);
            let successor = text(&op["successorSessionId"]);
            let mut successor_owns = op["committed"] == true || op["taskTransferCommitted"] == true;
            let mut refused = None;
            if !successor_owns && op["transferIntent"] == true {
                match tasks.adopt(source, successor) {
                    Ok(()) => successor_owns = true,
                    Err(error) => refused = Some(error.to_string()),
                }
            }
            let held = op["deliveries"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|d| d["kind"] == "message" && d["status"] == "pending")
                .count();
            self.change(id, |o| {
                for d in o["deliveries"].as_array_mut().unwrap() {
                    if d["status"] == "sending" {
                        d["status"] = "uncertain".into();
                        d["error"] = "Host stopped before acknowledgement was recorded".into();
                    }
                }
                if let Some(error) = &refused {
                    o["phase"] = "recovery-required".into();
                    o["error"] = format!("Task transfer refused at startup: {error}").into();
                } else if successor_owns {
                    o["committed"] = true.into();
                    o["taskTransferCommitted"] = true.into();
                    o["phase"] = "complete".into();
                    o["error"] = "Settled at startup: the successor owns the fleet; \
                        nothing was replayed"
                        .into();
                } else {
                    o["transferIntent"] = false.into();
                    o["phase"] = "cancelled".into();
                    o["error"] = "Settled at startup: the source keeps its fleet; \
                        nothing was replayed"
                        .into();
                }
                Ok(())
            })?;
            match refused {
                Some(error) => {
                    eprintln!("manager handoff {id} stays fenced: task transfer refused: {error}")
                }
                None => eprintln!(
                    "settled unfinished manager handoff {id} ({} owns the fleet; {held} held message(s) not delivered)",
                    if successor_owns { successor } else { source }
                ),
            }
        }
        Ok(())
    }
}
pub struct AdmissionGuard {
    state: Arc<ReplacementState>,
    ids: BTreeSet<SessionId>,
    manual: bool,
}
impl Drop for AdmissionGuard {
    fn drop(&mut self) {
        let mut active = self.state.active.lock().unwrap();
        if self.manual {
            let mut manual = self.state.manual.lock().unwrap();
            for id in &self.ids {
                manual.remove(id);
            }
        }
        for id in &self.ids {
            if let Some(n) = active.get_mut(id) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    active.remove(id);
                }
            }
        }
    }
}
fn read(path: &std::path::Path) -> Result<Journal> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Journal::default()),
        Err(e) => return Err(e.into()),
    };
    if bytes.len() > 8 * 1024 * 1024 {
        bail!("Replacement journal oversized");
    }
    let data: Journal = serde_json::from_slice(&bytes)?;
    validate(&data)?;
    Ok(data)
}
fn validate(data: &Journal) -> Result<()> {
    if data.version != 1 || data.launches.len() > 128 || data.operations.len() > 32 {
        bail!("Replacement journal format/capacity invalid");
    }
    let mut ids = BTreeSet::new();
    for op in &data.operations {
        if uuid::Uuid::parse_str(text(&op["operationId"])).is_err()
            || !ids.insert(text(&op["operationId"]))
            || text(&op["sourceSessionId"]).is_empty()
            || text(&op["successorSessionId"]).is_empty()
            || !matches!(
                text(&op["phase"]),
                "preparing"
                    | "spawning"
                    | "transferring"
                    | "binding"
                    | "activating"
                    | "complete"
                    | "failed"
                    | "cancelled"
                    | "recovery-required"
            )
            || !op["committed"].is_boolean()
            || !op["bound"].is_boolean()
            || !op["paneId"].is_string()
            || !op["workspaceId"].is_string()
            || op["launch"]["options"]["manager"] != true
            || op["launch"]["options"]["toolScope"] != "operator"
            || !op["launch"]["options"]["cwd"].is_string()
            || !op["signatures"].is_object()
            || !op["finishes"].is_object()
        {
            bail!("Replacement journal operation invalid; retained file requires inspection");
        }
        for key in ["workerIds", "taskIds"] {
            if !op[key]
                .as_array()
                .is_some_and(|a| a.iter().all(Value::is_string))
            {
                bail!("Replacement ownership IDs invalid");
            }
        }
        if !op["metadata"].as_array().is_some_and(|a| {
            a.iter()
                .all(|m| m["sessionId"].is_string() && m["cwd"].is_string())
        }) {
            bail!("Replacement metadata invalid");
        }
        if !op["deliveries"].as_array().is_some_and(|a| {
            a.len() <= 256
                && a.iter().all(|d| {
                    d["id"].is_string()
                        && d["text"].is_string()
                        && matches!(
                            text(&d["status"]),
                            "pending" | "sending" | "accepted" | "uncertain" | "reconciled"
                        )
                        && matches!(text(&d["kind"]), "preparation" | "kickoff" | "message")
                })
        }) {
            bail!("Replacement deliveries invalid");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_launch_and_a_replacement_under_way_need_their_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let state = ReplacementState::open(dir.path().join("replacements.json")).unwrap();
        let op = |id: &str, phase: &str, delivery: &str| {
            json!({"operationId":id,"sourceSessionId":format!("{id}-from"),
                "successorSessionId":format!("{id}-to"),"phase":phase,
                "deliveries":[{"status":delivery}]})
        };
        state.data.lock().unwrap().operations = vec![
            op("running", "preparing", "delivered"),
            op("telling", "complete", "uncertain"),
            op("over", "complete", "delivered"),
        ];
        state.active.lock().unwrap().insert("starting".into(), 1);
        let named = [
            "running-from",
            "running-to",
            "starting",
            "telling-from",
            "telling-to",
        ];
        assert_eq!(state.taking_part(), named.map(str::to_owned).into());
        // A fence against launches is not one of them.
        let _fence = state.manual_admission(&["old"]).unwrap();
        assert_eq!(state.taking_part(), named.map(str::to_owned).into());
    }
}
