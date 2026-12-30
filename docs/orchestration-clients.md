# Orchestration clients (opt-in)

Routewise serves OpenAI-style `GET /v1/models` and `POST /v1/chat/completions`. Use the **Routewise client bearer**, not a dashboard session, vendor key or OAuth token. `ROUTEWISE_BASE_URL` accepts an HTTPS origin (or HTTP loopback), optionally ending in `/v1`; default is `http://127.0.0.1:8766`. Supply `ROUTEWISE_API_KEY` through your existing secret environment, not in command arguments or generated files. The adapter requires Node 22+, has no dependencies and never writes client configuration.

```sh
node integrations/orchestration/client.mjs models
node integrations/orchestration/client.mjs sync hermes
node integrations/orchestration/client.mjs sync opencode
```

Use an exact `data[].id`, including any nested slashes. Select `auto` explicitly to return to legacy Auto; `auto-*` requires an enabled named profile. Direct does not fall back. Run sync again after catalog or entitlement changes; an old entry is not authorization. If discovery fails the command exits nonzero without emitting a replacement config. For remote endpoints, check the destination before providing a bearer; the adapter rejects redirects.

| Client | Connection and explicit selection | Limitations |
| --- | --- | --- |
| Hermes | Review and merge generated `model_aliases` into an isolated profile with custom-provider alias support (`base_url` and `key_env`). JSON output is also valid YAML. Select `/model rw-auto` or the generated `rw-id-…` alias whose `model` is the advertised ID. | Re-run sync and replace the generated aliases (remove stale aliases, keep unrelated entries). Alias metadata does not configure Hermes's capability registry. The legacy loopback plugin/`hermes-auto` are unchanged. |
| OpenCode | Review and merge the generated `provider.routewise` entry (schema `provider`/`npm`/`options`, `@ai-sdk/openai-compatible`). Select `routewise/auto` or `routewise/<exact-id>`; the outer `routewise/` is the OpenCode provider prefix, not part of the wire ID. Context window, output limit and capabilities shown in OpenCode are hints: missing context defaults to 100,000; output capped at 8,192 in the example. | Replace the generated `models` map rather than deep-merging old entries. Reload the client config after sync. Do not enable legacy routing switches or client fallback to test a direct route. |
| Codex CLI | [Opt-in stdio MCP TOML](../integrations/orchestration/codex.example.toml). Use `routewise_models`, then `routewise_chat` with explicit `model` and `prompt`. | This is an MCP tool, not a Codex model provider. Don't point Codex's Responses endpoint at Routewise. |
| Claude Code | [Opt-in stdio MCP JSON](../integrations/orchestration/claude.example.json) for an isolated project or `--mcp-config`; start with the two variables in the parent environment. Use the same two tools. | This is an MCP tool, not a Claude model provider. Don't point `ANTHROPIC_BASE_URL` (Messages API) at Routewise. |

For the MCP examples replace only the placeholder repository path, keep normal client tool approvals, and ask the host to call the tool with a particular discovered ID or `auto`. The bridge re-fetches the list on each tool discovery call (`routewise_models`) and checks the selection again before one text inference request. Host inference, billing and permissions are separate; a Routewise tool call can incur additional cost. There is no native model switching, host conversation forwarding, tool execution, file access, native subagents, streaming, or non-text input through MCP. `subscription_only` is an optional boolean restriction, not evidence of entitlement. MCP uses the ordinary bearer and does not expose agent-scoped metadata, panel calls or vendor credentials.

## Raw Chat and server-side grants

Use `chat` for the full Chat interface, including SSE, tools, attachments and metadata. It sends one body unchanged, without retry or automatic discovery, and copies the HTTP response body to stdout. For example:

```sh
node integrations/orchestration/client.mjs chat <<'JSON'
{"model":"auto","messages":[{"role":"user","content":"Reply OK."}],"stream":true}
JSON
```

For an **agent-bound** bearer provisioned by the operator, use the exact model from the signed-in agent assignment; that bearer does not access `/v1/models`. Do not give a scoped application the broader shared bearer just to populate a picker. For a granted root, supply `metadata.agent_id` and ordinary user messages (no client system/developer message). `chat --show-orchestration-id` prints only a valid `X-Routewise-Orchestration` response header to stderr; wait for successful completion before submitting a granted child with its `agent_id`, the returned `orchestration_id`, and `parent_agent_id`. The raw CLI does not spawn or schedule subagents itself. See [control API](orchestration-control-api.md) for the server-side lifetime and role rules.

`orchestration_id`, `agent_id`, `parent_agent_id`, `role`, `depth`, `priority`, `task_type`, `independent_review`, and `subscription_only` are untrusted. Account, binding, current grants, rule version, ancestry, budgets, capability and billing checks stay on the server. Leave `priority` unset in scoped calls. Do not use `task_type` or other metadata to try to select billing/routing policy. Native provider adapters may not expose or forward custom metadata; use raw Chat for scoped requests. A `403`, `404` or capability error is not an instruction to retry as Auto. Chat/SSE output is not a source of executable commands. Do not send confidential prompts or attachments without reviewing the upstream and Auto decision settings.

Under signed-in **API Keys → Legacy client registrations**, existing account-owned client IDs and grants keep their original behavior. The optional integration type changes the setup hint, not authorization, the active model, or routing policy. This section does not issue keys or run client sync.

**Managed API keys** are separate. Create a Client key with a named installation ID or a Shared key for several installations. Neither replaces the master key or grants panel access. New keys start with no grants. Selecting **Inherit router access** delegates model eligibility to current router policy; selected models require both the Auto/profile ID and its concrete model targets. Agent and workflow grants are explicit. Regeneration invalidates the previous token without resetting usage; revocation invalidates the existing token. Copy the issued token once and use the [local installer](../integrations/clients/README.md) on the client machine. The panel model preview does not test connectivity or inference.

## Local verification

```sh
cargo build --offline --locked
ROUTEWISE_BIN="$PWD/target/debug/routewise" node --test tests/orchestration_clients.mjs tests/standalone_smoke.mjs tests/orchestration_control.mjs
```

`ROUTEWISE_BROWSER` optionally points to local Chromium/Chrome for the signed-in panel fixture. The tests use loopback mocks, a real local router where applicable, and stdio protocol fixtures; no installed harness/version, production instance or vendor account is exercised.
