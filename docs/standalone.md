# Running Routewise on its own

Routewise is a server. It does **not** need Hermes, OpenCode or any other agent harness
installed. Those are only *clients* you may point at it. What it needs on the host are the
vendor tools for the subscriptions you want to use, or API keys.

## Upstreams and how each is reached

| Upstream (provider id) | Preferred transport | Used instead when the CLI is missing/signed out |
|---|---|---|
| ChatGPT Codex (`openai-codex`) | `codex` CLI (`codex login`) | OpenAI API key → `openai-api` |
| Claude (`anthropic` / `claude-code`) | `claude` CLI worker (`claude auth login`) | Anthropic API key → `anthropic-api` |
| OpenCode Go (`opencode-go`, `opencode-console`) | Go API key or `opencode-console login` | — |
| OpenRouter (`openrouter`) | API key | — |

`openai-api` and `anthropic-api` are also valid provider ids in `routes.json`
(`routes.subscription`, `decision_backends`) when you want API-key billing on purpose.

**API keys are metered.** A CLI transport is always preferred; the key is only used when the
CLI is unavailable. Use `routewise doctor` to see which transport each seat resolves to.
Decision backends named `anthropic` do not repurpose an available Claude Code login
as a Messages API credential: use `anthropic-api` explicitly for metered decision calls,
or another chat backend such as OpenCode Go. The Claude subscription runs only through
the configured Claude Code worker.
API-backed inference is labeled `api` in the ledger, and decision rows identify the
actual backend provider/model even when a decision response cannot be parsed.
Keep model ids valid for the API that will serve them (a Codex-only model id will 404 on the
OpenAI API; the request then fails over to the next candidate).

## Credentials (no Hermes involved)

Per provider, in this order: Routewise credential store (`credentials.json`, written by the
dashboard) > environment > env file (`$HERMES_HOME/.env` if that layout is in use, otherwise
`~/.config/routewise/env`). A store entry that is present but empty means "disconnected".

| Provider | Environment variables |
|---|---|
| OpenRouter | `ROUTEWISE_OPENROUTER_API_KEY`, `OPENROUTER_API_KEY` |
| OpenAI API | `ROUTEWISE_OPENAI_API_KEY`, `OPENAI_API_KEY` |
| Anthropic API | `ROUTEWISE_ANTHROPIC_API_KEY`, `ANTHROPIC_API_KEY` |

Endpoint overrides (gateways, tests): `ROUTEWISE_OPENAI_BASE_URL`, `ROUTEWISE_ANTHROPIC_BASE_URL`,
`ROUTEWISE_OPENROUTER_BASE_URL`. The dashboard API accepts keys at
`POST /api/integrations/{openrouter,openai-api,anthropic-api}` (`{"api_key": ...}` or `{"remove": true}`).

Without an OpenRouter key, routing decisions use `decision_backends` chat models
(e.g. `anthropic-api`, `opencode-go`); with none usable, the first subscription candidate is taken.

## Health and failover

Rate-limit/auth failures are recorded by Routewise itself and back the credential off
(`auth_health`), so failover works without any other tool. If the Hermes CLI happens to be
installed, its `hermes auth list` view is merged in as an extra source; it is never required.

## Check a host

```sh
routewise doctor          # table: provider, access, ready, via (cli | api_key), detail
routewise doctor --json
routewise setup-token     # initialize private server file; issue client keys in API Keys
routewise serve
```

## What still involves Hermes/OpenCode (all optional)

- `routewise install --hermes|--opencode` and `integrations/` (client plugins).
- `routewise route --run --harness hermes|opencode` (launches that client).
- `routewise import-outcomes` (reads Hermes sessions) and the skill bridge, which understands
  Hermes' `skill_view` tool results when a Hermes client sends them.

Smoke test with no CLIs on `PATH`: `cargo build --release && node --test tests/standalone_smoke.mjs`.
