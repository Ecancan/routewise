# Claude Code worker (`provider: claude-code`)

Claude Code runs on the router host as a **steerable worker**, not as a model API.
When policy delegates a prompt, the router executes the unmodified `claude` binary
(signed in on the host by the account owner) with `-p --output-format json`. Claude
uses its own tools in `claude_worker.workdir`; its final report is returned to the
harness as a plain assistant message (never `tool_calls`). The harness reviews it,
and the next user turn is re-decided by Jev: another provider may take over, or the
same Claude session resumes (`--resume`, only new messages are sent).

No OAuth token is read or forwarded. Delegated tool schemas from the harness are ignored.

## Config (`var/routes.json`, off by default)

```json
"claude_worker": {
  "enabled": true,
  "workdir": "/home/routewise/claude-workspace",
  "workloads": ["coding", "agentic"],
  "min_difficulty": "medium",
  "permission_mode": "acceptEdits",
  "allowed_tools": ["Read","Glob","Grep","Edit","Write","Bash(git:*)"],
  "disallowed_tools": ["Bash(sudo:*)","Bash(ssh:*)"],
  "max_turns": 25, "timeout_seconds": 3600, "model": ""
}
```

Failover: the original Jev/pool choice and remaining candidates form the chain; a
worker error (401/429/timeout/any) walks it exactly like other subscriptions.
Long tasks: for streaming requests the proxy opens the SSE stream immediately and sends
an empty-delta heartbeat chunk every 15 s while Claude works, so clients that drop silent
streams (Hermes: 180 s stale detector -> retry = duplicate worker run; OpenCode request
timeout) stay connected. `timeout_seconds` (default 3600) is then the only limit.
Non-streaming clients get no heartbeat and need their own HTTP timeout above it; the worker can touch anything the service user can,
so keep the tool allow-list tight.
Tests: the `claude_worker` unit tests in `src/upstream/claude_worker.rs` (`cargo test`).

## Full-permission mode (agent-services deployment)

The central VM runs the worker with unrestricted tools:

```json
"claude_worker": {"enabled": true, "workdir": "/home/routewise/claude-workspace",
  "workloads": ["coding", "agentic"], "min_difficulty": "medium",
  "permission_mode": "bypassPermissions", "allowed_tools": [], "disallowed_tools": [],
  "max_turns": 40, "timeout_seconds": 3600}
```

Empty tool lists mean no `--allowedTools`/`--disallowedTools` flags. With
`bypassPermissions` Claude can do anything the service user can (on that VM:
passwordless sudo, router token, Recall DB). Only enable it on a dedicated host.
The binary must be on the service PATH (e.g. `/usr/local/bin/claude` symlink);
`binary_path()` also checks `~/.local/bin/claude`.

Live verification (2026-12-09): coding/moderate prompts -> `provider=claude-code`;
an unrelated simple prompt in the same conversation re-routed to another
subscription; the next coding prompt resumed the same Claude session.
Failover rows now carry `model_reason=failover_from_<provider>`.

## Disconnects and retries

The worker runs to completion even if the client disconnects. Results are kept in
memory for 6 h keyed by router session + exact message list: an identical retry
(Hermes auto-retry, or the user re-sending) attaches to the running job or gets the
finished answer immediately, without re-running Claude. Errors are not cached.
The proxy cannot push into a harness session by itself (requests carry no harness
session id and `hermes send` only targets messaging platforms), so retry-delivery
is the mechanism.

## Proactive context compaction (60%)

`src/application/compaction.rs` runs before every upstream call (subscription candidates and OpenRouter;
skipped for image requests). When the estimated prompt (JSON chars / 4) passes
`threshold` (default 0.6) of the target model's context window, the older messages are
summarized into one system "Context compaction" message and only a recent tail (about
`tail_fraction` = 20% of the window, starting on a user/assistant message so tool results
are never orphaned) is sent verbatim. The summary is written by the target model when it is
Codex/OpenCode, otherwise by the first Codex/OpenCode subscription route (or
`summarizer`); an extractive excerpt is the fallback. It is cached per router session in
memory (24 h; lost on restart, then rebuilt once) and reused while the client resends the
same prefix, so the LLM summary runs once per compaction, not every turn. When the compacted
prompt fills up again, the previous summary plus the newly old messages are summarized again.
Streaming clients get heartbeats while a summary is being written.

The Claude worker's own session also grows with tool work the proxy never sees. After each
run the worker stores that session's context size (last top-level call: input + cache read +
cache creation). If it is over the threshold, the next turn drops `--resume` and continues in
a fresh Claude session seeded with the (compacted) transcript.

Built-in windows: Claude/Anthropic 200k, Codex/OpenAI 272k, others 128k, models with `[1m]`
1M. Config (`var/routes.json`, all optional):

```json
"context_compaction": {"enabled": true, "threshold": 0.6, "tail_fraction": 0.2,
  "transcript_chars": 120000, "default_window": 128000,
  "windows": {"openai-codex/gpt-6.3-astra": 400000, "opencode-go": 128000},
  "summarizer": {"provider": "openai-codex", "model": "gpt-6.2-sol"}}
```

## Context handoff on failover

When a provider hits its limit and the chain moves to the next model, the harness only
holds final assistant messages, so the new model used to start nearly cold. `src/application/handoff.rs`
now compresses the earlier conversation into one system "handoff briefing" and keeps the
current task (from the last user message on) verbatim, with old tool results clipped.
The interrupted Claude worker's partial progress (tool calls, notes) is included.
Codex/OpenCode targets get an LLM-written summary (extractive excerpt if that call fails);
a Claude worker target gets the excerpt, since it keeps its own session.
Triggers when earlier context exceeds `handoff.min_chars` (default 30000) or a worker was
interrupted. Config (`var/routes.json`, all optional): `"handoff": {"enabled": true,
"min_chars": 30000, "transcript_chars": 120000, "tail_tool_chars": 4000}`.
