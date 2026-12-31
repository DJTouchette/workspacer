use super::*;
use rusqlite::{
    Connection, params_from_iter,
    types::{Value as Sql, ValueRef},
};
pub fn query(db: &Connection, sql: &str, params: Vec<Sql>) -> Result<Vec<Value>> {
    let mut statement = db.prepare(sql)?;
    let names: Vec<String> = statement
        .column_names()
        .iter()
        .map(|s| s.to_string())
        .collect();
    let rows = statement.query_map(params_from_iter(params), |row| {
        let mut out = json!({});
        for (i, name) in names.iter().enumerate() {
            out[name] = match row.get_ref(i)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(v) => v.into(),
                ValueRef::Real(v) => json!(v),
                ValueRef::Text(v) => String::from_utf8_lossy(v).into_owned().into(),
                ValueRef::Blob(_) => Value::Null,
            };
        }
        Ok(out)
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}
fn filter(provider: Option<&str>, since: Option<&str>, alias: &str) -> (String, Vec<Sql>) {
    let mut clauses = Vec::new();
    let mut params = Vec::new();
    if let Some(p) = provider.filter(|p| !p.is_empty()) {
        if p == "claude" {
            clauses.push(format!("({alias}provider='' OR {alias}provider='claude')"));
        } else {
            clauses.push(format!("{alias}provider=?"));
            params.push(p.to_string().into());
        }
    }
    if let Some(s) = since.filter(|s| !s.is_empty()) {
        clauses.push(format!("{alias}started_at>=?"));
        params.push(s.to_string().into());
    }
    (
        if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        },
        params,
    )
}
pub fn read(db: &Connection, method: &str, input: &Value, now_ms: i64) -> Result<Value> {
    let provider = input["provider"].as_str();
    let since = input["since"]
        .as_str()
        .map(|s| iso(&s.into()))
        .filter(|s| !s.is_empty());
    if input
        .get("since")
        .is_some_and(|v| !v.is_null() && v != &json!("") && v != &json!(false))
        && since.is_none()
    {
        bail!("Invalid analytics time range");
    }
    let (where_, params) = filter(provider, since.as_deref(), "");
    let (unpriced, of_model, of_session) = (unpriced(""), unpriced("smu."), unpriced("sh."));
    if method == "analytics.recent" {
        let limit = input["limit"]
            .as_f64()
            .map(|n| n.floor().clamp(1., 10000.) as i64)
            .unwrap_or(100);
        // A deleted session only counts in the totals: it has no row to show.
        let deleted = format!("session_id GLOB '{}*'", forget::ANONYMOUS);
        let listed = if where_.is_empty() {
            format!("WHERE NOT {deleted}")
        } else {
            format!("{where_} AND NOT {deleted}")
        };
        let mut params = params;
        params.push(limit.into());
        return Ok(query(db,&format!("SELECT session_id AS sessionId,cwd,agent_name AS agentName,provider,model,git_branch AS gitBranch,started_at AS startedAt,ended_at AS endedAt,duration_ms AS durationMs,input_tokens AS inputTokens,output_tokens AS outputTokens,cost_usd AS costUSD,{unpriced} AS unpricedTokens,peak_context AS peakContext,tool_calls AS toolCalls,message_count AS messageCount,subagent_count AS subagentCount,workflow_runs AS workflowRuns,workflow_failed AS workflowFailed,status FROM session_history {listed} ORDER BY (CASE WHEN started_at='' THEN updated_at ELSE started_at END) DESC LIMIT ?"),params)?.into());
    }
    let totals=query(db,&format!("SELECT COUNT(*) AS sessions,COALESCE(SUM(cost_usd),0) AS costUSD,COALESCE(SUM(input_tokens),0) AS inputTokens,COALESCE(SUM(output_tokens),0) AS outputTokens,COALESCE(SUM({unpriced}),0) AS unpricedTokens,COALESCE(SUM(tool_calls),0) AS toolCalls,COALESCE(SUM(duration_ms),0) AS durationMs,COALESCE(SUM(workflow_runs),0) AS workflowRuns,COALESCE(SUM(CASE WHEN COALESCE(cost_usd,0)=0 AND COALESCE(input_tokens,0)=0 AND COALESCE(output_tokens,0)=0 THEN 1 ELSE 0 END),0) AS unrecordedSessions FROM session_history {where_}"),params.clone())?.remove(0);
    let day_limit = since
        .as_deref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|t| {
            ((now_ms - t.timestamp_millis()) as f64 / 86_400_000.)
                .ceil()
                .max(1.) as i64
        })
        .unwrap_or(90);
    let and = if where_.is_empty() {
        "WHERE".into()
    } else {
        format!("{where_} AND")
    };
    let mut day_params = params.clone();
    day_params.push(day_limit.into());
    let mut days = query(
        db,
        &format!(
            "SELECT substr(started_at,1,10) AS key,COUNT(*) AS sessions,COALESCE(SUM(cost_usd),0) AS costUSD,COALESCE(SUM(input_tokens+output_tokens),0) AS tokens,COALESCE(SUM({unpriced}),0) AS unpricedTokens FROM session_history {and} started_at!='' GROUP BY key ORDER BY key DESC LIMIT ?"
        ),
        day_params,
    )?;
    days.reverse();
    let projects = query(
        db,
        &format!(
            "SELECT cwd AS key,COUNT(*) AS sessions,COALESCE(SUM(cost_usd),0) AS costUSD,COALESCE(SUM(input_tokens+output_tokens),0) AS tokens,COALESCE(SUM({unpriced}),0) AS unpricedTokens FROM session_history {where_} GROUP BY cwd ORDER BY costUSD DESC,tokens DESC LIMIT 12"
        ),
        params,
    )?;
    let (aliased, mut model_params) = filter(provider, since.as_deref(), "sh.");
    let and = if aliased.is_empty() {
        "WHERE".into()
    } else {
        format!("{aliased} AND")
    };
    model_params.extend(model_params.clone());
    let models = query(
        db,
        &format!(
            "SELECT CASE WHEN model='' THEN '(unknown)' ELSE model END AS key,COUNT(DISTINCT session_id) AS sessions,COALESCE(SUM(cost_usd),0) AS costUSD,COALESCE(SUM(tokens),0) AS tokens,COALESCE(SUM(unpriced),0) AS unpricedTokens FROM (SELECT smu.session_id,smu.model,smu.cost_usd,{of_model} AS unpriced,smu.input_tokens+smu.output_tokens AS tokens FROM session_model_usage smu JOIN session_history sh ON sh.session_id=smu.session_id {aliased} UNION ALL SELECT sh.session_id,sh.model,sh.cost_usd,{of_session} AS unpriced,sh.input_tokens+sh.output_tokens AS tokens FROM session_history sh {and} NOT EXISTS(SELECT 1 FROM session_model_usage smu WHERE smu.session_id=sh.session_id)) GROUP BY key ORDER BY costUSD DESC,tokens DESC LIMIT 12"
        ),
        model_params,
    )?;
    let (time, params) = filter(None, since.as_deref(), "");
    let providers = query(
        db,
        &format!(
            "SELECT CASE WHEN provider='' THEN 'claude' ELSE provider END AS key,COUNT(*) AS sessions,COALESCE(SUM(cost_usd),0) AS costUSD,COALESCE(SUM(input_tokens+output_tokens),0) AS tokens,COALESCE(SUM({unpriced}),0) AS unpricedTokens FROM session_history {time} GROUP BY key ORDER BY costUSD DESC,tokens DESC"
        ),
        params,
    )?;
    Ok(
        json!({"totals":totals,"byDay":days,"byProject":projects,"byModel":models,"byProvider":providers}),
    )
}
/// The tokens a row's cost leaves out, for a store that has no count of its
/// own: rows written before the count, or imported, left tokens without a
/// price at a cost of nothing.
fn unpriced(alias: &str) -> String {
    format!(
        "COALESCE({alias}unpriced_tokens,CASE WHEN COALESCE({alias}cost_usd,0)=0 THEN {alias}input_tokens+{alias}output_tokens ELSE 0 END)"
    )
}
/// Indexes no query was faster for: every read adds up most of the table.
/// An older version of this hub creates them again.
const RETIRED_INDEXES: [&str; 4] = [
    "idx_session_history_cwd",
    "idx_session_history_model",
    "idx_session_history_provider",
    "idx_session_model_usage_model",
];
/// Whether the store is as [`prepare`] and [`add_unpriced`] leave it, so that
/// opening it needs no write lock.
pub fn settled(db: &Connection) -> Result<bool> {
    let made = query(db, "SELECT name FROM sqlite_master", vec![])?;
    let has = |name: &str| made.iter().any(|row| row["name"] == name);
    let wanted = [
        "session_history",
        "idx_session_history_started",
        "session_model_usage",
        "analytics_sources",
        "forgotten_sessions",
        "counted_sources",
        "copied_sessions",
    ];
    if !wanted.into_iter().all(has) || has_retired(db)? {
        return Ok(false);
    }
    for (table, column) in [
        ("session_history", "provider"),
        ("session_history", "unpriced_tokens"),
        ("session_model_usage", "unpriced_tokens"),
    ] {
        if !has_column(db, table, column)? {
            return Ok(false);
        }
    }
    let uncounted = "SELECT 1 FROM session_model_usage WHERE cost_usd>0 AND unpriced_tokens IS NULL UNION ALL SELECT 1 FROM session_history WHERE cost_usd>0 AND unpriced_tokens IS NULL LIMIT 1";
    Ok(query(db, uncounted, vec![])?.is_empty())
}
/// Whether an older version of this hub used the store last.
pub fn has_retired(db: &Connection) -> Result<bool> {
    let indexes = query(
        db,
        "SELECT name FROM sqlite_master WHERE type='index'",
        vec![],
    )?;
    Ok(indexes
        .iter()
        .any(|row| RETIRED_INDEXES.contains(&text(&row["name"]))))
}
/// Rewrite the file without what older versions deleted from it (they left
/// the text readable), and only then drop their indexes: those say that this
/// is still to do.
pub fn clean(db: &Connection) -> Result<()> {
    db.execute_batch("VACUUM")?;
    for index in RETIRED_INDEXES {
        db.execute_batch(&format!("DROP INDEX IF EXISTS {index};"))?;
    }
    Ok(())
}
/// Create what is missing.
pub fn prepare(db: &Connection) -> Result<()> {
    db.execute_batch(include_str!("schema.sql"))?;
    if !has_column(db, "session_history", "provider")? {
        db.execute_batch("ALTER TABLE session_history ADD COLUMN provider TEXT DEFAULT '';")?;
    }
    Ok(())
}
fn has_column(db: &Connection, table: &str, column: &str) -> Result<bool> {
    let columns = query(db, &format!("PRAGMA table_info({table})"), vec![])?;
    Ok(columns.iter().any(|row| row["name"] == column))
}
/// Add the count of tokens with no known price where it is missing, and take
/// back the rate that was once guessed for them. That is for the providers
/// whose cost is our own estimate; the others report theirs.
pub fn add_unpriced(db: &Connection, priced: impl Fn(&str) -> bool) -> Result<()> {
    for table in ["session_history", "session_model_usage"] {
        if !has_column(db, table, "unpriced_tokens")? {
            db.execute_batch(&format!(
                "ALTER TABLE {table} ADD COLUMN unpriced_tokens INTEGER"
            ))?;
        }
    }
    const GUESSED: &str = "FROM session_model_usage WHERE model=?1 AND cost_usd>0 AND unpriced_tokens IS NULL AND session_id IN (SELECT session_id FROM session_history WHERE provider IN ('','claude','codex','copilot'))";
    for row in query(
        db,
        "SELECT DISTINCT model FROM session_model_usage WHERE cost_usd>0 AND unpriced_tokens IS NULL",
        vec![],
    )? {
        let model = text(&row["model"]);
        if priced(model) {
            continue;
        }
        db.execute(
            &format!("UPDATE session_history SET unpriced_tokens=COALESCE(unpriced_tokens,0)+guess.tokens,cost_usd=MAX(0,cost_usd-guess.cost) FROM (SELECT session_id AS id,input_tokens+output_tokens AS tokens,cost_usd AS cost {GUESSED}) AS guess WHERE session_id=guess.id"),
            [model],
        )?;
        db.execute(
            &format!("UPDATE session_model_usage SET unpriced_tokens=input_tokens+output_tokens,cost_usd=0 WHERE rowid IN (SELECT rowid {GUESSED})"),
            [model],
        )?;
    }
    // The same for estimates recorded before usage was split by model.
    const UNSPLIT: &str = "provider IN ('codex','copilot') AND cost_usd>0 AND unpriced_tokens IS NULL AND NOT EXISTS(SELECT 1 FROM session_model_usage smu WHERE smu.session_id=session_history.session_id)";
    for row in query(
        db,
        &format!("SELECT DISTINCT model FROM session_history WHERE model!='' AND {UNSPLIT}"),
        vec![],
    )? {
        let model = text(&row["model"]);
        if !priced(model) {
            db.execute(
                &format!("UPDATE session_history SET unpriced_tokens=input_tokens+output_tokens,cost_usd=0 WHERE model=?1 AND {UNSPLIT}"),
                [model],
            )?;
        }
    }
    Ok(())
}
/// Mark the rows [`add_unpriced`] left as they are: their cost is right. Until
/// then it looks at them at every start.
pub fn settle(db: &Connection) -> Result<()> {
    for table in ["session_history", "session_model_usage"] {
        db.execute(
            &format!(
                "UPDATE {table} SET unpriced_tokens=0 WHERE cost_usd>0 AND unpriced_tokens IS NULL"
            ),
            [],
        )?;
    }
    Ok(())
}
/// The models of session `id` that have tokens without a price.
pub fn unpriced_models(db: &Connection, id: &str) -> Result<Vec<String>> {
    let sql = "SELECT model FROM session_model_usage WHERE session_id=? AND unpriced_tokens>0";
    let rows = query(db, sql, vec![id.to_string().into()])?;
    Ok(rows.iter().map(|row| text(&row["model"]).into()).collect())
}
/// Session `id`'s recorded usage by model.
pub fn models(db: &Connection, id: &str) -> Result<serde_json::Map<String, Value>> {
    let sql = format!(
        "SELECT model,input_tokens AS inputTokens,output_tokens AS outputTokens,cost_usd AS costUSD,{} AS unpricedTokens FROM session_model_usage WHERE session_id=?",
        unpriced("")
    );
    let rows = query(db, &sql, vec![id.to_string().into()])?;
    Ok(rows
        .into_iter()
        .map(|row| (text(&row["model"]).to_owned(), row))
        .collect())
}
/// session_history's columns and the record keys they are written from.
const FIELDS: &[(&str, &str)] = &[
    ("session_id", "sessionId"),
    ("cwd", "cwd"),
    ("agent_name", "agentName"),
    ("provider", "provider"),
    ("model", "model"),
    ("git_branch", "gitBranch"),
    ("started_at", "startedAt"),
    ("ended_at", "endedAt"),
    ("duration_ms", "durationMs"),
    ("input_tokens", "inputTokens"),
    ("output_tokens", "outputTokens"),
    ("cost_usd", "costUSD"),
    ("unpriced_tokens", "unpricedTokens"),
    ("peak_context", "peakContext"),
    ("tool_calls", "toolCalls"),
    ("message_count", "messageCount"),
    ("subagent_count", "subagentCount"),
    ("workflow_runs", "workflowRuns"),
    ("workflow_failed", "workflowFailed"),
    ("status", "status"),
    ("updated_at", "updatedAt"),
];
/// Whether writing `record` would leave the `prior` row as it is: nothing but
/// the update stamp differs, and a live session's running duration moved by
/// less than a minute.
pub fn unchanged(prior: &Value, record: &Value) -> bool {
    fn text(v: &Value) -> String {
        match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        }
    }
    prior.is_object()
        && FIELDS.iter().all(|(column, key)| {
            let (old, new) = (&prior[*column], &record[*key]);
            match *column {
                "updated_at" => true,
                "duration_ms" => (n(&[old]) - n(&[new])).abs() < 60_000.,
                _ => match (old.as_f64(), new.as_f64()) {
                    (Some(a), Some(b)) => (a - b).abs() < 1e-9,
                    _ => text(old) == text(new),
                },
            }
        })
}
pub fn record(db: &Connection, row: &Value) -> Result<()> {
    let columns = FIELDS.iter().map(|f| f.0).collect::<Vec<_>>().join(",");
    let binds = vec!["?"; FIELDS.len()].join(",");
    let updates = FIELDS
        .iter()
        .filter(|f| !matches!(f.0, "session_id" | "started_at"))
        .map(|f| format!("{}=excluded.{}", f.0, f.0))
        .collect::<Vec<_>>()
        .join(",");
    let values = FIELDS.iter().map(|(_, key)| match &row[*key] {
        Value::String(s) => Sql::Text(s.clone()),
        Value::Number(n) => n
            .as_i64()
            .map(Sql::Integer)
            .unwrap_or_else(|| Sql::Real(n.as_f64().unwrap_or(0.))),
        // Not counted yet: see `unpriced`.
        Value::Null if *key == "unpricedTokens" => Sql::Null,
        _ => Sql::Text(String::new()),
    });
    db.execute(&format!("INSERT INTO session_history({columns}) VALUES({binds}) ON CONFLICT(session_id) DO UPDATE SET {updates}"),params_from_iter(values))?;
    Ok(())
}
