CREATE TABLE IF NOT EXISTS session_history (
 session_id TEXT PRIMARY KEY,cwd TEXT DEFAULT '',agent_name TEXT DEFAULT '',model TEXT DEFAULT '',git_branch TEXT DEFAULT '',
 started_at TEXT DEFAULT '',ended_at TEXT DEFAULT '',duration_ms INTEGER DEFAULT 0,input_tokens INTEGER DEFAULT 0,output_tokens INTEGER DEFAULT 0,
 cost_usd REAL DEFAULT 0,peak_context INTEGER DEFAULT 0,tool_calls INTEGER DEFAULT 0,message_count INTEGER DEFAULT 0,subagent_count INTEGER DEFAULT 0,
 workflow_runs INTEGER DEFAULT 0,workflow_failed INTEGER DEFAULT 0,status TEXT DEFAULT 'active',updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_session_history_started ON session_history(started_at);
CREATE TABLE IF NOT EXISTS session_model_usage (
 session_id TEXT NOT NULL,model TEXT NOT NULL,input_tokens INTEGER DEFAULT 0,output_tokens INTEGER DEFAULT 0,cost_usd REAL DEFAULT 0,updated_at TEXT NOT NULL,
 PRIMARY KEY(session_id,model)
);
CREATE TABLE IF NOT EXISTS analytics_sources (session_id TEXT PRIMARY KEY,fingerprint TEXT NOT NULL);
-- Sessions deleted from History, and when (Unix milliseconds): what they used
-- before that is in the totals already (see forget.rs).
CREATE TABLE IF NOT EXISTS forgotten_sessions (session_id TEXT PRIMARY KEY,forgotten_at INTEGER NOT NULL);
-- Outside conversations whose usage up to counted_until (Unix milliseconds) is in the
-- rows of deleted sessions.
CREATE TABLE IF NOT EXISTS counted_sources (session_id TEXT PRIMARY KEY,counted_until INTEGER NOT NULL);
-- Sessions that continue a conversation: a copy of an outside one, or their
-- own after they were deleted. What such a session says it used before
-- counted_until is in the totals already; baseline is that part where only
-- running totals are known.
CREATE TABLE IF NOT EXISTS copied_sessions (session_id TEXT PRIMARY KEY,source_id TEXT NOT NULL,copied_at INTEGER NOT NULL,counted_until INTEGER NOT NULL,baseline TEXT);
