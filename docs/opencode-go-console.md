# OpenCode Go credentials

`go_subscription.complete()` tries credentials in order:

1. Go API key: `OPENCODE_GO_API_KEY`, else `~/.local/share/opencode/auth.json` → `opencode-go` (`type: api`).
2. OpenCode Console sign-in: `opencode-console token --json` (`npm i -g @opencode/console`, then
   `opencode-console login`, device code). The token is cached until shortly before expiry.

A credential refused with 401/403 (e.g. a key that can read `/usage` but gets
`permission_error: This API key can't call models`) is skipped for an hour and the next
one is used. Quota errors (429) are not retried on another credential. Every response
must still report Go billing: `balance`/`byok` (top-level `opencode` or
`usage.opencode`) is rejected. Disable the Console path with `ROUTEWISE_GO_CONSOLE=0`.
Override the binary with `OPENCODE_CONSOLE_CLI`.

Verified on agent-services (2026-12-09): usage-only API key → 403 → Console token →
`billing_source: go`, cost 0.
