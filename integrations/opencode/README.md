# OpenCode 1.19.6 with Routewise

Use an active Client or Shared key from **API Keys**, with explicit model access. Never use the server `routewise-token` file, even on loopback.

For a local Routewise server, merge `provider.routewise` from [provider.json](provider.json) into `~/.config/opencode/opencode.jsonc`. Preserve other providers and any existing remote HTTPS endpoint or credential reference. The example reads `ROUTEWISE_API_KEY` from the client environment; set it to the Routewise bearer token, not an upstream provider key.

Check that `opencode models routewise` lists `routewise/auto`. If not, fix provider registration first: OpenCode can report `ProviderModelNotFoundError` as a generic server error before contacting Routewise.

## Verify a native child session

Run in an empty directory. This sends a live request and may consume provider quota.

```sh
opencode run -m routewise/auto --format json <<'PROMPT'
Call the native task tool once with subagent_type general. Ask it to return the word LEMON backwards. Reply only with the child result.
PROMPT
```

Look for a `tool_use` event with `part.tool` equal to `task` and `part.state.status` equal to `completed`. Check that the child session points to the parent, both sessions used `routewise/auto`, and the corresponding Routewise inference events completed. `NOMEL` alone is not proof: a worker can answer without starting an OpenCode child.
