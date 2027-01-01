# source me first: no real claude on PATH, no credentials in the environment
for v in $(env | cut -d= -f1 | grep -E '^(CLAUDE|ANTHROPIC|OPENAI|CODEX|COPILOT|GITHUB|GH_|WKS_|WORKSPACER|MCP)'); do unset $v; done
export S=/tmp/claude-0/s/685939380405/scratchpad K=/tmp/claude-0/s/685939380405/scratchpad/kit
export PATH=/tmp/claude-0/s/685939380405/scratchpad/path:/usr/local/bin:/usr/bin:/bin
export WKS_CLAUDE_BIN=/nonexistent/claude WORKSPACER_USAGE_POLL_ON_BOOT=0
export WKS_SHIM=/tmp/claude-0/s/685939380405/scratchpad/bin/head/release/wks-shim AGENTS_PY=/tmp/claude-0/s/685939380405/scratchpad/w/head/services/claudemon/tests/support/agents.py
export COV_ROOTS=${COV_ROOTS:-/tmp/claude-0/s/685939380405/scratchpad/roots} COV_SHOTS=${COV_SHOTS:-/tmp/claude-0/s/685939380405/scratchpad/shots}
