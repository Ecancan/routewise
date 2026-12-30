# Routewise as an ACP v1 agent

Use an active Client or Shared key from **API Keys**, with explicit model access. Never use the server `routewise-token` file, even on loopback.

Enable ACP in Dashboard → Integrations. Run the standalone adapter **on the IDE machine**. In an ACP stdio editor use command `node` (22+) and argument `/absolute/path/to/routewise-acp.mjs`. No SSH, VM, Hermes or OpenCode is required.

- `ROUTEWISE_URL`: the local proxy origin (e.g. `http://127.0.0.1:8766`) or the existing remote HTTPS origin, without `/v1`. Redirects are not followed.
- `ROUTEWISE_TOKEN_FILE`: path to a private local file containing the Routewise client bearer, not the dashboard password. Put the path, not the bearer, in the editor configuration. The adapter rereads the file on each operation; if the file is unavailable or invalid it does not use another credential. Existing launchers can still use `ROUTEWISE_TOKEN` when no file is configured.
- `ROUTEWISE_MODEL` (optional): exact initial model ID. Without it, new sessions pick `auto` if advertised, otherwise the first allowed model. An unavailable explicit default or an empty catalog fails session setup.

Each session exposes the bearer-scoped `/v1/models` catalog in both ACP config options and legacy model selection. Switching models affects only that session and keeps its text history. The adapter rechecks the model before each prompt; a revoked token or removed model stops the turn without switching models. If the IDE still shows an old list, open a new session to refresh it. `initialize` verifies only the stdio handshake; `session/new` checks authenticated discovery.

Text chat only: session history is held in memory and sent with each request. The adapter emits a single text update per completed turn. Cancellation aborts the HTTP request, not necessarily upstream work. No access to IDE files, terminals, permission forwarding or MCP servers. The switch gates this bridge's requests, not ordinary authenticated HTTP clients. Auto decisions may send prompt excerpts to the classifier; conversation history goes to the executing provider.

## Router-side ACP client

Off by default. The router service looks for `codex-acp` and `claude-agent-acp` on PATH (packages `@agentclientprotocol/codex-acp` and `@agentclientprotocol/claude-agent-acp`). Use only on an isolated worker host with trusted local executables. Presence does not prove authentication, subscription coverage, or model support. Verify billing before enabling. Native keeps the existing CLI path; Auto prefers ACP for compatible text chats. Forced ACP rejects missing adapters or unsupported messages. API-only providers stay on HTTP. No automatic grants of ACP permission requests. This is not a sandbox: adapters may use their own server-side tools. Each outgoing turn starts a new adapter session.

Run `node integrations/acp/test.mjs` for the isolated IDE bridge test.
