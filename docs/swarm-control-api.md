# Swarm control API

This branch adds policy management only. The inference branch must bind the persisted policy to authenticated client identity; a client registration here is **not** a credential. No API accepts or returns provider credentials, bearer tokens, or client secrets as policy fields. Do not place sensitive values in rule text.

## Sessions and ownership

Sign in at `POST /api/session` with a dashboard email and password. Use the resulting `rw_session` cookie; a bearer alone cannot access any `/api/swarm` route. Accounts with an initial or reset password must first use `POST /api/account/password`. Use `POST /api/logout` with `{}` to revoke the current session and expire the cookie. Sessions do not survive a restart. JSON responses, including errors, use `Cache-Control: no-store`.

All management requests require the configured loopback Host/port or allow-listed HTTPS host. Swarm writes additionally require the exact same-origin `Origin`; a foreign, empty or ambiguous Origin is rejected. `/v1/chat/completions` requires the separate inference bearer even when the dashboard session is present.

`catalog`, `profiles`, and `scheduler` are instance-wide: authenticated accounts may read; only the instance administrator can change them or administer dashboard accounts. Set `ROUTEWISE_DASHBOARD_EMAIL` to the intended administrator (it is also the initial seed email); installations with a non-default seed email should keep this setting present. Agents, orchestrations, and clients are owned by the account that created them. Cross-account reads and updates appear as 404; references must resolve to records of the same owner. Delete an account's owned records before removing that account. The instance administrator is trusted to reset account credentials.

`/api/config`, `/api/activity`, `/api/worker/live`, and evolution logs require an account session with a changed password. Legacy config GET and POST never expose or accept `swarm`. The unauthenticated `/api/stats` response retains legacy overview aggregates, not individual log records or Swarm configuration. Existing bearer-authenticated aggregate `/api/usage` is unchanged.

## Routes

| Path | GET | PUT | DELETE |
| --- | --- | --- | --- |
| `/api/swarm` | Six sections filtered to the current account | — | — |
| `/api/swarm/{catalog,profiles,scheduler}` | Shared section | Replace section with JSON object | Reset section to defaults |
| `/api/swarm/{agents,orchestrations,clients}` | Current account's records keyed by ID | — | — |
| `/api/swarm/{agents,orchestrations,clients}/{id}` | Get owned record | Create (201) or replace (200) | Delete owned record (200) |

Record IDs use 1–64 ASCII letters, digits, `-`, `_`, and are unique within each instance-wide section. The server assigns an immutable `owner`; omit it from writes. Unknown fields are rejected. PUT uses `application/json` and a 256 KiB limit. Deleting a referenced record is rejected; remove its references first. Each write validates the full candidate, then atomically writes the configured routes file before publishing it to readers. Separate requests are separate transactions.

| Section | Write shape |
| --- | --- |
| `catalog` | `{ "enabled": true, "allow": ["provider/model"], "deny": ["provider/namespace/model"] }`. Optional fields; omit `allow` for eligible Matrix candidates; `allow: []` means no direct models. Visibility does not grant entitlement. |
| `profiles` | `{ "auto-fast": { "enabled": true } }`. Known profiles: `auto-fast`, `auto-quality`, `auto-economy`, `auto-coding`, `auto-reasoning`, `auto-worker`, `auto-orchestrator`. |
| `agents/{id}` | `{ "role": "worker", "model": "auto", "rule": "Plain text or Markdown" }`. Roles: `orchestrator`, `worker`, `reviewer`. Model: `auto`, known profile, or syntactically valid `provider/model`. The first rule is required; later PUTs may omit it to retain history. Distinct content appends a server-numbered `{version,content}` entry to `rules` (up to 64 versions, 16 KiB each); submitting the current text again does not append. To restore old text, submit it as a new version. Deleting the record deletes its history. |
| `orchestrations/{id}` | `{ "nodes": {"start":"agent1","done":"agent2"}, "edges":[["start","done"]] }`. Nodes reference agent IDs; edges point from prerequisite to dependent. Cycles, missing nodes, and duplicate edges are rejected. |
| `scheduler` | Optional overrides for `max_concurrent`, `root_reserve`, `max_queue`, `queue_timeout_ms`, `agent`, `swarm`, `providers`. `agent` and `swarm` accept `max_tokens`, `max_cost_microusd`, `max_depth`; provider entries accept `max_concurrent`, `requests_per_minute`, `cooldown_ms`. Amounts are integers; 1 USD = 1,000,000 micro-USD. Missing fields use scheduler defaults. |
| `clients/{id}` | `{ "enabled": true, "agents": ["agent1"], "orchestrations": ["graph1"] }`. The two reference lists are optional. No bearer/key field is accepted. |

The request metadata `swarm_id`, `agent_id`, `parent_agent_id`, `role`, `depth`, `priority`, `task_type`, `independent_review`, and `subscription_only` never authorizes policy changes. The integration layer must resolve identity, roles, relationship and entitlements independently of such fields. This control branch does not execute DAGs, apply scheduler policy, or issue per-client bearers.

## Offline verification

```sh
cargo test --locked --offline
cargo build --locked --offline
node --test tests/swarm_control.mjs
```

The HTTP fixture uses a fresh config, account, token and state directory under `target/`, a loopback listener on a fresh port, no real provider credentials, and no real inference.
