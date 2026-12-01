use super::*;
impl TaskStore {
    // The owned-mutation contract (id, owner, cwd, revision, authorizer) plus
    // the two edits; every other `mutate_owned` caller spells it the same way.
    #[allow(clippy::too_many_arguments)]
    pub fn update_references(
        &self,
        id: &str,
        owner: &str,
        cwd: &str,
        expected: u64,
        upsert: Option<&Value>,
        removals: Option<&Value>,
        authorize: impl FnOnce() -> Result<()>,
    ) -> Result<Value> {
        self.mutate_owned(id, owner, cwd, expected, authorize, |task| {
            if task.get("dispatchReservation").is_some() {
                bail!("Task dispatch is in progress");
            }
            let links = references::apply(task.get("links"), upsert, removals)?;
            if task.get("links").unwrap_or(&json!({})) != &links {
                task["links"] = links;
                link_audit(
                    task,
                    "manager",
                    "Task references recorded by manager from conversation",
                );
            }
            Ok(())
        })
    }
}
fn link_audit(task: &mut Value, actor: &str, reason: &str) {
    if !task["audit"].is_array() {
        task["audit"] = json!([]);
    }
    task["audit"].as_array_mut().unwrap().push(json!({"id":uuid::Uuid::new_v4().to_string(),"actor":actor,"action":"links","reason":reason,"createdAt":now()}));
    cap_link_audit(task)
}
fn cap_link_audit(task: &mut Value) {
    if let Some(a) = task.get_mut("audit").and_then(Value::as_array_mut) {
        let mut count = 0;
        a.reverse();
        a.retain(|e| {
            if e["action"] == "waive" {
                true
            } else if e["action"] == "links" {
                count += 1;
                count <= 40
            } else {
                false
            }
        });
        a.reverse();
    }
}
