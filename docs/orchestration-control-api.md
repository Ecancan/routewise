# Orchestration control API

Client registration is **not** a credential. No API accepts or returns provider credentials, bearer tokens, or client secrets as policy fields. Do not place sensitive values in rule text: the selected inference provider receives it.

## Sessions and ownership

Sign in at `POST /api/session` with a dashboard email and password. Use the resulting `rw_session` cookie; a bearer alone cannot access any `/api/orchestration` route. Accounts with an initial or reset password must first use `POST /api/account/password`. Use `POST /api/logout` with `{}` to revoke the current session and expire the cookie. Sessions do not survive a restart. JSON responses, including errors, use `Cache-Control: no-store`.

All management requests require the configured loopback Host/port or allow-listed HTTPS host. Orchestration writes additionally require the exact same-origin `Origin`; a foreign, empty or ambiguous Origin is rejected. `/v1/chat/completions` requires the separate inference bearer even when the dashboard session is present.

`catalog`, `profiles`, and `scheduler` are instance-wide: authenticated accounts may read; only the instance administrator can change them or administer dashboard accounts. Set `ROUTEWISE_DASHBOARD_EMAIL` to the intended administrator (it is also the initial seed email); installations with a non-default seed email should keep this setting present. Agents, workflows, and clients are owned by the account that created them. Cross-account reads and updates appear as 404; references must resolve to records of the same owner. Delete an account's owned records before removing that account. The instance administrator is trusted to reset account credentials.

`/api/config`, `/api/activity`, `/api/worker/live`, and evolution logs require an account session with a changed password. Legacy config GET and POST never expose or accept `orchestration`. The unauthenticated `/api/stats` response retains legacy overview aggregates, not individual log records or orchestration configuration. Existing bearer-authenticated aggregate `/api/usage` is unchanged.

### Worker progress migration — release gate

`GET /api/worker/live` remains account-session-only. Anonymous requests and clients using only a bearer still receive HTTP 401. Do not share dashboard session cookies with clients.

The opt-in client route is `GET /v1/worker/live?session=<url-encoded session>&after=<cursor>`. For each new `POST /v1/chat/completions`, generate 32 bytes with the OS CSPRNG and send the lowercase hex in `X-Routewise-Progress`, with `X-Routewise-Session` set to a nonempty printable ASCII session label (up to 200 bytes, no spaces). Poll the same server concurrently with the exact session label, **same inference bearer** and same `X-Routewise-Progress` header. A dashboard cookie, session label or body metadata alone never authorizes polling. Treat the progress header as a secret: use HTTPS for remote connections, do not log it or put it in URLs, metadata, persistent client headers or upstream requests. Use a fresh scope per HTTP request, including retries; an existing scope cannot be rebound (409).

The response is `{events, done, next_after}` with `Cache-Control: no-store`. Start at `after=0` and echo `next_after` unchanged (legacy offsets 0–200 remain accepted). The feed contains only bounded, allowlisted worker lifecycle metadata; it is not the dashboard journal, final answer, tool arguments/results or private reasoning. `done` marks the end of the request, not successful inference; use the completion response for the result. Missing bearer: 401. Missing, mismatched, expired or not-yet-registered scope: 404. Keep retries for the admission race bounded. In-memory only: up to 200 events per request and 256 retained requests, with a one-hour maximum lifetime and at most two minutes after completion, all cleared on restart. A full registry rejects new opt-in scopes with 429, not ordinary completions.

Before release, update both server and client transport; proxies must forward the progress header to Routewise on both requests without recording it. Hermes: pass `ProgressScope(session).headers()` on the actual completion and consume `poll_live_events(scope)` concurrently. OpenCode: use `createProgressScope(session)`, pass `scope.headers` on the actual completion and run `pollLiveEventsLoop(scope, onEvent)` concurrently. These repo adapters require an integration at the outbound completion boundary; provider registration/catalog sync and the legacy OpenCode prompt/model-switch hook do not enable polling. Leave model switching disabled. Validate each migrated transport with a paused worker and confirm progress before completion, cursor and isolation; verify SSE separately. Until the installed transports are migrated and verified, existing polling clients still lose progress.

## Routes

`/api/swarm` remains a compatibility alias, including `/orchestrations` and the old JSON names in responses. Both prefixes use the same authorization, ownership checks, request limits and state; no redirect is involved. New clients should use `/api/orchestration` and `/workflows`. The dashboard also accepts the old `#/swarm` bookmark.

Existing configuration is read without an offline conversion. The next successful config write saves `orchestration`, `workflows`, and the scheduler's `orchestration` budget key. Run snapshots keep their IDs; old snapshots are normalized when loaded. The usage ledger upgrades its table and ID column transactionally. Back up the routes file and both databases before upgrading if rollback to an older binary is required. Mixed old/new keys with conflicting values are rejected rather than silently merged. The old binding environment variable, `swarm_id` request metadata, `X-Routewise-Swarm` response header, and legacy client entry point remain supported.

| Path | GET | PUT | DELETE |
| --- | --- | --- | --- |
| `/api/orchestration` | Six sections filtered to the current account | — | — |
| `/api/orchestration/options` | `{administrator,models}`: Matrix model IDs for the editor, not an entitlement or live provider probe | — | — |
| `/api/orchestration/{catalog,profiles,scheduler}` | Shared section | Replace section with JSON object | Reset section to defaults |
| `/api/orchestration/{agents,workflows,clients}` | Current account's records keyed by ID | — | — |
| `/api/orchestration/{agents,workflows,clients}/{id}` | Get owned record | Create (201) or replace (200) | Delete owned record (200) |
| `/api/orchestration/monitor` | Owned execution and, for administrators, scheduler status | — | — |
| `/api/orchestration/runs` | Owned run summaries | — | — |
| `/api/orchestration/runs/{id}` | Run snapshot | Start an owned workflow run | — |
| `/api/orchestration/runs/{id}/{priority,reassign,cancel}` | — | Apply a run control | — |

Record IDs use 1–64 ASCII letters, digits, `-`, `_`, and are unique within each instance-wide section. The server assigns an immutable `owner`; omit it from writes. Unknown fields are rejected. PUT uses `application/json` and a 256 KiB limit. Deleting a referenced record is rejected; remove its references first. Each write validates the full candidate, then atomically writes the configured routes file before publishing it to readers. Separate requests are separate transactions.

| Section | Write shape |
| --- | --- |
| `catalog` | `{ "enabled": true, "allow": ["provider/model"], "deny": ["provider/namespace/model"] }`. Optional fields; `enabled: false` disables direct IDs only. Omit `allow` for eligible Matrix candidates; `allow: []` leaves no direct or named-profile candidates. Visibility does not grant entitlement. |
| `profiles` | `{ "auto-fast": { "enabled": true, "pools": { "fast-local": { "name": "Fast models", "models": ["provider/model"] } }, "active_pool": "fast-local" } }`. Known profiles: `auto-fast`, `auto-quality`, `auto-economy`, `auto-coding`, `auto-reasoning`, `auto-worker`, `auto-orchestrator`. |
| `agents/{id}` | `{ "role": "worker", "model": "auto", "rule": "Plain text or Markdown" }`. Roles: `orchestrator`, `worker`, `reviewer`. Model: `auto`, known profile, or syntactically valid `provider/model`. The first rule is required; later PUTs may omit it to retain history. Distinct content appends a server-numbered `{version,content}` entry to `rules` (up to 64 versions, 16 KiB each); submitting the current text again does not append. To restore old text, submit it as a new version. Deleting the record deletes its history. |
| `workflows/{id}` | `{ "nodes": {"start":"agent1","done":"agent2"}, "edges":[["start","done"]] }`. Nodes reference agent IDs; edges point from prerequisite to dependent. Cycles, missing nodes, and duplicate edges are rejected. |
| `scheduler` | Optional overrides for `max_concurrent`, `root_reserve`, `max_queue`, `queue_timeout_ms`, `agent`, `orchestration`, `providers`. `agent` and `orchestration` accept `max_tokens`, `max_cost_microusd`, `max_depth`; provider entries accept `max_concurrent`, `requests_per_minute`, `cooldown_ms`. Amounts are integers; 1 USD = 1,000,000 micro-USD. Missing fields use scheduler defaults. |
| `clients/{id}` | `{ "enabled": true, "agents": ["agent1"], "workflows": ["graph1"], "integration": "hermes" }`. The two reference lists and `integration` are optional. Supported setup hints: `hermes`, `opencode`, `codex`, and `claude`. The hint does not alter authorization or routing. No bearer/key field is accepted. |

`PUT /api/orchestration/profiles` replaces the whole profiles section; retain profiles you are not changing. For built-in profiles, `pools` and `active_pool` are optional. Omit `active_pool` for the dynamic default; do not send `null` or `default`. Each profile accepts up to 32 named pools. Pool IDs use 1–48 ASCII letters, digits, `-`, and `_`; `default` is reserved (case-insensitive). A pool has a nonblank name of up to 120 UTF-8 bytes without control characters, and 1–2,048 distinct full `provider/model` IDs. The 256 KiB limit applies to the entire PUT. An active pool must refer to an entry in that profile. Rejected writes leave existing config unchanged.

The section accepts up to 39 entries, including any built-ins. A custom ID starts with `auto-`, followed by lowercase ASCII letters or digits in hyphen-separated segments, and is at most 64 bytes. A custom profile requires an `active_pool` and a `strategy` equal to one of the seven built-in IDs. The strategy borrows the ranking formula, never the built-in profile's pool. Agents may reference custom IDs; a referenced profile cannot be deleted. Disabling a profile leaves assignments intact but stops those DAG nodes before inference.

## Scoped inference

The shared inference bearer can discover models and request ordinary Auto, enabled profiles and direct completions, **not** run registered agents. For scoped POST `/v1/chat/completions`, independently provision a high-entropy random bearer (at least 32 characters) to the client. Set the server-only `ROUTEWISE_ORCHESTRATION_BINDINGS` environment variable to a JSON object keyed by lowercase SHA-256 hex digest of each bearer, with values shaped like `{"owner":"user@example.test","client":"runner"}`. Never use the shared token, put bindings in routes.json, or send them as metadata. Rotate bindings on restart and before reusing deleted IDs. Client disable and agent grant changes affect new requests. No DAG execution or credential issuance.

Use the assigned `model` exactly. Alongside `messages`, provide `metadata: {"agent_id":"lead"}` for a granted orchestrator root. Read `X-Routewise-Orchestration` from its successful JSON or SSE response; wait for completion. For a child send `metadata: {"agent_id":"review","parent_agent_id":"lead","orchestration_id":"<returned ID>"}`. Parent and child must be granted to the same enabled client and owner. An orchestrator can have workers and reviewers; a worker can have reviewers. Only a completed, recorded parent qualifies. One dispatch per agent ID per orchestration, no client-selected root ID. In-memory registry: one hour per entry, 4096 entries, cleared on restart. A new root is a new operation, not an idempotent replay.

Latest agent rule is prepended as system content. Optional `rule_version`, `depth` and `role` are assertions only. Scoped priority and identity overrides are rejected; `task_type` is not authority. `subscription_only:true` narrows transport and propagates to children. `independent_review:true` requires a parent and excludes its actual model (also mandatory for reviewers). Metadata keys can instead be top-level, never duplicated. Missing grants or invalid scope: 403; no eligible target: 404; scheduler denial: 429. Never blindly replay a failed or disconnected call.

Profiles intersect the active pool (or all models for the dynamic default) with the effective catalog and filter for transport, billing, modality, tools and context before deterministic ranking. If no member qualifies, inference returns 404; a failed inference never retries outside the pool. The client discovery API omits profiles without eligible members and does not publish pool names, IDs, or membership. Fast uses latency then a quota proxy if unavailable; quality uses general quality; economy minimizes quota cost; coding and reasoning use specialist benchmarks. Worker blends agentic/coding performance, speed and cost; orchestrator prioritizes reasoning, agentic and general quality plus tool support. Scoped `auto` uses role ranking (reviewer: reasoning). Ordinary `auto` retains legacy routing and direct model requests are unchanged. The wire model is always the requested alias.

## Monitoring and admission

`GET /api/orchestration/monitor` requires a ready dashboard session. `runs` contains the newest 200 owned inference events joined to `orchestration_runs` by `event_id`, including `parent_event_id`, the validated `requested_model` alias where recorded, actual model/provider, role, depth, rule version, usage, `cost_basis`, `latency_ms` and `error_class`. Only the administrator receives the aggregate `scheduler` snapshot. The monitor does not expose rules, prompts, credentials or other accounts' runs.

Scheduler and provider inventory load at startup. Restart after changing scheduler settings or registering a new provider; active budgets are never split by hot-swapping schedulers. The permit covers each answer attempt, not routing decisions, catalog probes or compaction. Queued disconnects cancel admission; running blocking transports retain capacity through cleanup. Missing output limit defaults to 4096. Reservations use serialized request bytes, framing and output cap, with context allowance for images and workers. For metered routes supply a trusted Matrix `max_usd_per_m` upper price (USD per million tokens); unknown prices reserve 1 USD. Unreported dimensions consume their reservation. These estimates are not vendor billing caps; worker multi-turn consumption and unpriced endpoints can exceed estimates. Use provider-side hard limits for those deployments.

## Offline verification

```sh
cargo test --locked --offline
cargo build --locked --offline
ROUTEWISE_BIN="$PWD/target/debug/routewise" node --test tests/orchestration_control.mjs tests/standalone_smoke.mjs
```

The HTTP fixture uses a fresh config, account, token and state directory under `target/`, a loopback listener on a fresh port, no real provider credentials, and no real inference.
