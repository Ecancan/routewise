# Routewise as an ACP v1 agent

Enable ACP in Dashboard → Integrations. In an ACP stdio editor configure command `node` (22+), argument `/absolute/path/to/integrations/acp/routewise-acp.mjs`. Provide `ROUTEWISE_URL` (HTTPS origin without `/v1`) and `ROUTEWISE_TOKEN` (client bearer, not dashboard password) via the editor's protected environment. Optional `ROUTEWISE_MODEL` defaults to `auto`. No Hermes or OpenCode installation required.

Text chat only: session history is held in memory and sent with each request. The adapter emits a single text update per completed turn. Cancellation aborts the HTTP request, not necessarily upstream work. No access to IDE files, terminals, permission forwarding or MCP servers. The switch gates this bridge's requests, not ordinary authenticated HTTP clients. Auto decisions may send prompt excerpts to the classifier; conversation history goes to the executing provider.

## Router-side ACP client

Off by default. The router service looks for `codex-acp` and `claude-agent-acp` on PATH (packages `@agentclientprotocol/codex-acp` and `@agentclientprotocol/claude-agent-acp`). Use only on an isolated worker host with trusted local executables. Presence does not prove authentication, subscription coverage, or model support. Verify billing before enabling. Native keeps the existing CLI path; Auto prefers ACP for compatible text chats. Forced ACP rejects missing adapters or unsupported messages. API-only providers stay on HTTP. No automatic grants of ACP permission requests. This is not a sandbox: adapters may use their own server-side tools. Each outgoing turn starts a new adapter session.

Run `node integrations/acp/test.mjs` for the isolated IDE bridge test.
