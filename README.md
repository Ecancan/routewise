# Routewise — Self-Hosted OpenAI-Compatible LLM Router for Codex, Claude Code, OpenCode Go and OpenRouter

> Route every prompt from your AI coding agents to the subscription you already pay for — **ChatGPT Codex**, **Claude Code** or **OpenCode Go** — behind one OpenAI-compatible model called `auto`, with automatic failover to **OpenRouter** when a plan hits its limit. Hermes Agent and OpenCode see a single endpoint; Routewise decides where each turn runs.

[![GitHub](https://img.shields.io/badge/GitHub-Ecancan/routewise-black?logo=github)](https://github.com/Ecancan/routewise)
[![License: MIT](https://img.shields.io/badge/License-MIT-green.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.80+-orange.svg?logo=rust)](https://www.rust-lang.org/)
[![Tailscale](https://img.shields.io/badge/Private%20access-Tailscale-blue?logo=tailscale)](https://tailscale.com/)

---

## What Routewise does

Routewise is a **self-hosted, OpenAI-compatible LLM router** that puts your existing AI subscriptions behind a single endpoint. Instead of giving every agent its own API keys and model list, your clients (Hermes Agent, OpenCode, or any OpenAI-compatible client) talk to Routewise on model `auto`, and Routewise:

- **Routes subscription-first:** classifies each prompt (workload, difficulty, quick action) and sends it to a subscription with remaining quota — ChatGPT **Codex**, **Claude Code** or **OpenCode Go**. A classified quick action (switch something, read a value, check a status) goes to the fastest eligible model in the enabled `auto-quick` profile pool.
- **Fails over automatically:** when a subscription is rate-limited or returns an auth error, the next candidate is tried, then OpenRouter.
- **Guards your budget:** optional `fallback_free_only` uses only verified zero-price OpenRouter models — never a paid model by surprise.
- **Runs Claude Code as a worker:** hard coding and agentic tasks run in the official `claude` CLI with its own tools; the report comes back to your agent and the next prompt is routed again.
- **Stays private:** listens on loopback (`127.0.0.1`); you publish it to your machines over **Tailscale** with a required bearer token. Vendor logins never leave the server.
- **Reports usage:** routing decisions, reasons, tokens and reported spend per provider through an authenticated dashboard and `/api/usage`, `/api/limits` endpoints.

```
Hermes / OpenCode / any OpenAI client
        │  model: auto  (HTTPS, tailnet only, bearer token)
        ▼
tailscale serve :443  ──►  Routewise 127.0.0.1:8766
                              │ 1. classify the prompt (workload, difficulty)
                              │ 2. pick a subscription that still has quota
                              ▼
   ┌──────────────┬────────────────┬──────────────────┬──────────────────────────┐
   │ Codex        │ OpenCode Go    │ Claude Code      │ OpenRouter               │
   │ (CLI app-    │ (API key or    │ (worker: runs    │ (budget / verified-free  │
   │  server)     │ Console login) │ its own tools)   │ fallback)                │
   └──────────────┴────────────────┴──────────────────┴──────────────────────────┘
```

---

## Requirements

### Server

| Requirement | Minimum | Notes |
|---|---|---|
| OS | Debian 12/13 or Ubuntu 22.04+ | Any systemd Linux works; a small VM or LXC is enough |
| CPU / RAM / disk | 2 vCPU, 2 GiB RAM, 20 GiB | Claude Code worker tasks need the RAM |
| Rust toolchain | 1.80+ | Build only; `scripts/install.sh` installs it with rustup when missing. The service is one native binary |
| C compiler | any | Build only, for the bundled SQLite (`build-essential` / Xcode Command Line Tools) |
| Node.js | 22+ | For the vendor CLIs (Codex, Claude Code, OpenCode Console) |
| Network | Outbound HTTPS | No inbound ports are opened |
| Tailscale | Installed and logged in | Used for private HTTPS access over your tailnet |

### Subscriptions and keys

| Provider | What you need | How it is used | Required? |
|---|---|---|---|
| OpenRouter | API key (`sk-or-…`) with a small credit balance | Routing decisions, budget fallback, free-model fallback | **Yes** |
| ChatGPT Codex | ChatGPT plan with Codex access | `codex` CLI device login on the server | Optional |
| OpenCode Go | OpenCode Go plan | Go API key **with model access**, or OpenCode Console sign-in | Optional |
| Claude Code | Claude Pro/Max plan | Official `claude` CLI signed in on the server, used as a worker | Optional |

At least one subscription is recommended; without any, Routewise still works on OpenRouter alone.

---

## Quick start (loopback only)

```bash
git clone https://github.com/Ecancan/routewise.git && cd routewise
scripts/install.sh                      # builds bin/routewise (installs Rust via rustup if needed)
mkdir -p var && cp data/routes.example.json var/routes.json
bin/routewise setup-token
OPENROUTER_API_KEY=sk-or-... scripts/serve.sh   # http://127.0.0.1:8766/health
```

> Install from Git. The unrelated `routewise` package on PyPI is **not** this project. Already running a 0.3 (Python) install? See [Upgrading](#upgrading).

Sign in at `/dashboard#/api-keys`, issue a Client or Shared key with model access, and load it privately as `ROUTEWISE_API_KEY`. Never use the server installation file, even on loopback.

```bash
printf 'Authorization: Bearer %s\n' "${ROUTEWISE_API_KEY:?}" | curl -s -H @- http://127.0.0.1:8766/v1/chat/completions \
  -H "Content-Type: application/json" \
  -d '{"model":"auto","messages":[{"role":"user","content":"Say OK"}]}'
```

---

## Full self-hosted installation (production on Linux)

This guide installs Routewise on one Linux server, connects every subscription on that server, and exposes it privately over Tailscale so all your machines share one router. Time: about 45 minutes. Result: `https://<router-host>.<tailnet>.ts.net/v1` serving model `auto`, reachable only from your tailnet, protected by a bearer token.

### Step 1 — Prepare the server

```bash
sudo apt update
sudo apt install -y git build-essential curl sqlite3 ca-certificates
sudo useradd --create-home --shell /bin/bash routewise
```

Install Node.js 22 (needed for the vendor CLIs):

```bash
curl -fsSL https://deb.nodesource.com/setup_22.x | sudo -E bash -
sudo apt install -y nodejs
node --version   # v22.x or newer
```

Install Tailscale and join your tailnet:

```bash
curl -fsSL https://tailscale.com/install.sh | sh
sudo tailscale up
sudo tailscale set --operator=routewise   # lets the service user manage `tailscale serve`
```

**Check:** `tailscale status` lists the server, and the server can reach `https://openrouter.ai`.

### Step 2 — Install Routewise

```bash
sudo mkdir -p /opt/routewise && sudo chown routewise: /opt/routewise
sudo -iu routewise
git clone https://github.com/Ecancan/routewise.git /opt/routewise
cd /opt/routewise
scripts/install.sh --no-restart        # Rust toolchain (rustup, if missing) + release build into bin/
cargo test --locked                     # optional: the unit tests
```

**Check:** `bin/routewise version` prints the version (`routewise 0.4.0` or newer). `scripts/install.sh` also links `~/.local/bin/routewise`, so `routewise` works from any directory once `~/.local/bin` is on `PATH`.

#### Optional ACP adapters


Run `scripts/install.sh --with-acp --no-restart` with npm available to install pinned Codex and Claude adapters and their private Node runtime under `bin/acp/`. On the next start, `scripts/serve.sh` discovers them automatically. Installation does not enable ACP or authenticate providers. The default install does not require npm.

### Step 3 — Create the routing config

```bash
mkdir -p var
cp data/routes.example.json var/routes.json
```

Edit `var/routes.json`. The settings that matter for a server install:

```json
{
  "routing_mode": "subscription_pool",
  "fallback_free_only": true,
  "premium_enabled": false,
  "routes": {
    "subscription": [
      {"provider": "openai-codex", "model": "<codex model>", "credential": "openai-codex"},
      {"provider": "opencode-go",  "model": "glm-5.3-flash", "credential": "opencode-go"}
    ]
  },
  "allowed_hosts": ["<router-host>.<tailnet>.ts.net"]
}
```

- `subscription` is a **priority-ordered** failover list. Use model IDs your account really has; never guess them.
- `fallback_free_only: true` means "when every subscription fails, use only verified zero-price OpenRouter models, never a paid one". Without it the metered OpenRouter fallback picks its model from the live catalog; `budget_enabled: true` makes that choice (and the pool ranking) favor the cheapest adequate model, `premium_enabled: true` lifts the price caps.
- `allowed_hosts` is filled in at [Step 9](#step-9--publish-privately-with-tailscale).

Initialize the private server file (mode `0600`). Keep it on upgrades. It is not a client key and grants no HTTP access:

```bash
bin/routewise setup-token
```

**Check:** `ls -l ~/.config/routewise/` shows `routewise-token` with `-rw-------`.

### Step 4 — Add the OpenRouter API key

The key lives in a root-owned environment file read by systemd, never in the repository:

```bash
sudo install -d -m 0750 /etc/routewise
sudo install -m 0640 -o root -g routewise /dev/null /etc/routewise/env
sudoedit /etc/routewise/env   # add one line: OPENROUTER_API_KEY=sk-or-...
```

**Check:** `sudo grep -c '^OPENROUTER_API_KEY=' /etc/routewise/env` prints `1`.

Add `ROUTEWISE_DASHBOARD_EMAIL=<you@example.com>` to the same file. On first start the router creates that dashboard account; set `ROUTEWISE_DASHBOARD_PASSWORD` too if you want to choose the initial password.

### Step 5 — Connect the ChatGPT Codex subscription

Requires a ChatGPT plan with Codex access. Routewise talks to the official `codex` CLI (`codex app-server`), so the login is the CLI's own:

```bash
sudo npm install -g @openai/codex
sudo -iu routewise codex login --device-auth
```

Open the printed URL on any device, sign in with your ChatGPT account and enter the one-time code:

```bash
sudo -iu routewise codex login status   # "Logged in using ChatGPT"
```

Pick the model ID your account offers (`codex` → `/model`) and put it in `routes.subscription`.

### Step 6 — Connect the OpenCode Go subscription

Requires an active OpenCode Go plan. Routewise accepts either credential below and tries them in this order, skipping one that is refused (401/403) for an hour.

**Option A — OpenCode Console sign-in (recommended):**

```bash
sudo npm install -g @opencode/console
sudo -iu routewise opencode-console login   # device code; pick the workspace that owns the Go plan
sudo -iu routewise opencode-console token --json >/dev/null && echo OK
```

**Option B — Go API key:**

```bash
sudo -iu routewise opencode auth login -p opencode-go   # paste the key in the prompt, not in a chat
```

The key must have **model access**. A key that returns `403 permission_error: This API key can't call models` cannot run inference — create a new key in the workspace that owns the Go plan, or use Option A.

**Billing guard:** every Go response must report `billing_source: go`. Responses billed to balance or BYOK are rejected, so an Extra Usage setting can never silently charge you.

**Check:** `opencode run -m opencode-go/glm-5.3-flash "Reply OK"` (as the `routewise` user) answers.

### Step 7 — Connect Claude Code as a worker

Requires a Claude Pro or Max plan and the official Claude Code CLI. Routewise never reads or forwards Claude credentials; it only starts the signed-in `claude` binary:

```bash
sudo -iu routewise bash -c 'curl -fsSL https://claude.ai/install.sh | bash'
sudo ln -sf /home/routewise/.local/bin/claude /usr/local/bin/claude   # systemd does not load ~/.local/bin
sudo -iu routewise claude          # choose "Claude account with subscription", finish browser login, then /exit
sudo -iu routewise claude auth status    # "loggedIn": true, "authMethod": "claude.ai"
```

Enable the worker in `var/routes.json`:

```json
"claude_worker": {
  "enabled": true,
  "workdir": "/home/routewise/claude-workspace",
  "workloads": ["coding", "agentic"],
  "min_difficulty": "medium",
  "permission_mode": "acceptEdits",
  "allowed_tools": ["Read", "Glob", "Grep", "Edit", "Write", "Bash(git:*)", "Bash(python3:*)"],
  "disallowed_tools": ["Bash(sudo:*)", "Bash(ssh:*)"],
  "max_turns": 40,
  "timeout_seconds": 3600
}
```

- Coding and agentic tasks of medium difficulty or harder can go to Claude when the turn can run entirely on the worker host.
- Client functions are not VM permissions. Requests advertising actions (even with `tool_choice: "auto"`), explicit tool choices including `none`, and client tool continuations stay on transports that return tool calls to the client. The `skill` / `skill_view` document bridge is the exception for automatic skill lookup. `pool_with_tools` does not override this boundary. For VM-only work, omit client actions.
- A missing required function or a worker-only configuration with no client route returns HTTP 400 before worker execution, including for streaming requests. Literal `/Users/` and `/Volumes/` paths and `mcp__…` names in the latest user message are conservative hints, not filesystem probes. To require a specific tool, send its definition and a named `tool_choice`; the router cannot infer every local reference or verify the client's filesystem permissions.
- Full access (`"permission_mode": "bypassPermissions"`, empty tool lists) lets Claude do anything the service user can — only use it on a dedicated VM and never give that user passwordless `sudo` unless you accept that.
- For streaming clients Routewise sends a heartbeat every 15 s while Claude works, so agents do not drop the connection.

**Check:** `echo "Reply exactly OK" | sudo -iu routewise claude -p --output-format json` returns `"is_error":false`.

### Step 8 — Run Routewise as a systemd service

Create `/etc/systemd/system/routewise.service`:

```ini
[Unit]
Description=Routewise LLM router (loopback 127.0.0.1:8766)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=routewise
WorkingDirectory=/opt/routewise
EnvironmentFile=-/etc/routewise/env
ExecStart=/bin/sh /opt/routewise/scripts/serve.sh
Restart=always
RestartSec=5

[Install]
WantedBy=multi-user.target
```

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now routewise
curl -s http://127.0.0.1:8766/health
```

**Check:** `/health` returns `{"status": "ok", ...}` and `systemctl is-active routewise` prints `active`.

`scripts/serve.sh` runs `bin/routewise`; if the binary is missing or older than the checkout it rebuilds it first, so the unit never needs to change across upgrades.

### Step 9 — Publish privately with Tailscale

Routewise always listens on `127.0.0.1` and accepts remote requests only on an allow-listed **HTTPS DNS name on port 443**. Tailscale provides exactly that, without opening a port:

```bash
sudo -iu routewise tailscale serve --bg --https=443 http://127.0.0.1:8766
tailscale status --self --json | jq -r '.Self.DNSName | rtrimstr(".")'   # or read "DNSName" from: tailscale status --self --json
```

Put that DNS name in `allowed_hosts` in `var/routes.json`, then restart:

```bash
sudo systemctl restart routewise
```

**Check:** from another tailnet machine, `curl https://<router-host>.<tailnet>.ts.net/health` answers, and a completion **without** the bearer token returns `401`.

### Step 10 — Connect Hermes Agent and OpenCode

Sign in to **API Keys** (`/dashboard#/api-keys`) as administrator. Issue a Client key per installation (or an intentional Shared key), set model permissions and save the one-time value privately. For `auto`, grant the alias and allowed concrete targets, or explicitly inherit router access. Keep file-based keys at mode `0600` without a trailing newline. Never distribute `routewise-token`.

**Hermes Agent** — create a model-provider plugin:

```yaml
# ~/.hermes/plugins/model-providers/routewise-remote/plugin.yaml
name: routewise-remote
kind: model-provider
version: 0.1.0
description: Routewise over Tailscale; keeps auto visible.
```

```python
# ~/.hermes/plugins/model-providers/routewise-remote/__init__.py
from providers import register_provider
from providers.base import ProviderProfile

register_provider(ProviderProfile(
    name="routewise-remote", display_name="Routewise (remote)",
    base_url="https://<router-host>.<tailnet>.ts.net/v1", auth_type="api_key",
    env_vars=("ROUTEWISE_REMOTE_API_KEY",),
    supports_health_check=False, supports_model_listing=False,
    supports_vision=True,
    fallback_models=("auto",),
    model_capabilities={"auto": {"supports_tools": True, "supports_vision": True, "context_window": 100000}},
))
```

Add an alias in `~/.hermes/config.yaml` and the token to `~/.hermes/.env` as `ROUTEWISE_REMOTE_API_KEY`:

```yaml
model:
  aliases:
    routewise:
      provider: routewise-remote
      model: auto
      base_url: https://<router-host>.<tailnet>.ts.net/v1
      key_env: ROUTEWISE_REMOTE_API_KEY
```

Restart the gateway (`hermes gateway restart`) and select `/model routewise`.

An optional status command: copy `integrations/hermes/routewise-status/` to `~/.hermes/plugins/routewise-status/`, set `ROUTEWISE_STATUS_URL` in `~/.hermes/.env`, run `hermes plugins enable routewise-status`, and use `/routewise`, `/routewise 7d`, `/routewise models` or `/routewise limits`.

**OpenCode** — add a provider to `~/.config/opencode/opencode.json` (OpenCode 2.4+):

```json
{
  "provider": {
    "routewise": {
      "name": "Routewise",
      "npm": "@ai-sdk/openai-compatible",
      "options": {
        "baseURL": "https://<router-host>.<tailnet>.ts.net/v1",
        "apiKey": "{file:~/.config/routewise/remote-token}",
        "timeout": false
      },
      "models": { "auto": { "name": "Auto", "tool_call": true, "attachment": true, "modalities": {"input": ["text", "image"], "output": ["text"]} } }
    }
  }
}
```

[Existing installations: opt in to image input](integrations/vision.md).

Run `opencode models | grep routewise` and select `routewise/auto`.

**Check:** both clients list the `auto` model under Routewise.

### Step 11 — Verify every subscription end to end

A healthy `/health` proves nothing about inference. Verify each route with a real request:

```bash
URL='https://<router-host>.<tailnet>.ts.net/v1/chat/completions'
printf 'Authorization: Bearer %s\n' "$(cat ~/.config/routewise/remote-token)" | curl -s "$URL" -H @- -H 'content-type: application/json' \
  -d '{"model":"auto","messages":[{"role":"user","content":"Write a Python one-liner that reverses a string s."}]}'
```

Then read what actually ran, on the server:

```bash
sudo journalctl -u routewise -n 30 --no-pager | grep -E 'route=|failed'
sqlite3 ~/.config/routewise/routewise-usage.sqlite3 \
  "select provider, model, status, route, model_reason from events where kind='inference' order by id desc limit 5"
```

For Claude Code and Codex, count `kind='inference'` rows for a `turn_id`, including errors. Each row `id` represents one attempt; replaying a shared Claude job does not add another. `input_tokens` is fresh input, `cache_read_tokens` and `cache_write_tokens` are separate, and `output_tokens` is generated output. `prompt_tokens` already includes cache usage. Use `total_tokens` for the provider total, never add cache counts to it. Codex can report a total without a cache-write count. Missing measurements and incomplete aggregate counters are `null`, not zero. Older rows retain their original input semantics; no historical cache split is inferred.

| Subscription | Prompt that reaches it | Expect in the ledger |
|---|---|---|
| Codex | short coding question | `openai-codex … complete` |
| OpenCode Go | same, while Codex is limited | `opencode-go … complete`, reason `failover_from_openai-codex` |
| Claude Code | multi-step coding task ("create X, add tests, run them") | `claude-code … complete`, reason `claude_worker_delegate` |
| OpenRouter | everything else / all subscriptions limited | `openrouter … :free complete` |

Also confirm from Hermes: `hermes chat -m routewise -q 'Reply exactly OK' -Q`.

---

## Configuration reference

Routewise reads its machine state from `var/` (git-ignored, created on first run):

| File | Origin | Committed? |
|---|---|---|
| `var/routes.json` | copy of `routes.example.json`, then edited | no |
| `var/capability_matrix.{json,md}` | `routewise build-matrix` (also refreshed on demand by the server) | no |
| `var/dashboard-host.json` | hand-written machine label | no |

Environment overrides (read in `src/persistence/paths.rs`):

- `ROUTEWISE_VAR_DIR` — relocates `var/`
- `ROUTEWISE_CONFIG`, `ROUTEWISE_MATRIX`, `ROUTEWISE_STATE`, `HERMES_HOME` — override individual paths
- `ROUTEWISE_ROOT` — checkout to read `data/` from when the binary runs from elsewhere
- `ROUTEWISE_BIN` — binary the OpenCode plugin and the dashboard E2E fixture run (default: `bin/routewise`)

**Backwards compatibility:** old `JEV_ROUTER_*` / `JEV_AUTO_API_KEY` environment variables, `~/.config/jev-router`, `jev-auto-token`, `jev-auto-usage.sqlite3` and the `X-Jev-Session` / `X-Jev-Turn` headers are read when the new names are absent.

---

## Usage dashboard

The React + TypeScript + Vite dashboard lives in `dashboard/` — a separate frontend project that is never a runtime dependency of the server; only its build output is shipped. It shows routing decisions, reasons, tokens and reported spend per provider.

```bash
cd dashboard
npm ci
npm run typecheck && npm run lint && npm test && npm run build
npm run test:e2e        # Playwright, starts its own isolated server
```

`npm run build` writes `index.html` and hashed `assets/` into `data/dashboard/`; commit that output with the source change. The Rust binary serves those files, so installs never run Node. See [docs/README-dashboard.md](docs/README-dashboard.md) for the full command reference, serving/fallback behavior, and the API contract.

---

## Development

```bash
cargo test --locked                      # unit tests
cargo build --release && cp target/release/routewise bin/   # or: scripts/install.sh --no-restart
(cd integrations/opencode && npm ci) && node --test tests/test_plugin.mjs   # OpenCode plugin
bin/routewise build-matrix --no-probe
```

Available CLI commands:

```bash
routewise                  # serve the loopback provider (default; --port N)
routewise route            # route one turn via Jev
routewise doctor           # which upstreams are usable here (CLI or API key); no secrets printed
routewise install          # optional: register the provider with Hermes and/or OpenCode
routewise dashboard-user   # list dashboard accounts or set a password
routewise build-matrix     # rebuild the capability matrix
routewise setup-token      # initialize the private server file (not a client key)
routewise import-outcomes  # offline, opt-in import of Hermes sessions into evolution outcomes
routewise version
```

Layout:

```
src/                    the Rust server (single source of truth for behaviour)
  main.rs               CLI entry point
  paths.rs              every on-disk location, in one place
  router.rs             Jev decision core
  server.rs, proxy.rs   loopback HTTP server, transport per route
  pool.rs               subscription-pool scoring
  catalog.rs            OpenRouter model catalog + benchmarks
  ledger.rs             SQLite usage ledger
  auth_health.rs        credential exhaustion tracking
  management.rs         authenticated dashboard API
  codex.rs, go.rs       Codex app-server and OpenCode Go transports
  claude_worker.rs      Claude Code worker; skill_bridge.rs hands it the client's skills
  evolution/            live answer labeling, metrics, offline importer
  install.rs            provider registration + loopback token
data/                   tracked defaults: routes.example.json, dashboard/ (committed React build)
dashboard/              React + TypeScript + Vite source (own package.json)
scripts/                install.sh (install/upgrade/migrate), serve.sh (supervisor entry point)
tests/                  OpenCode plugin test, recorded HTTP cases (app-cases/)
deploy/                 LaunchAgent plist template, systemd units
integrations/           Hermes plugins (Python, loaded by Hermes itself), OpenCode plugin
docs/                   upgrading, dashboard and operational notes
bin/, target/           build output, git-ignored
var/                    machine state, git-ignored
```

`integrations/hermes/` stays Python because Hermes loads its plugins into its own Python process; the router itself contains no Python.

---

## Privacy and security

- Router bound to `127.0.0.1`; no LAN or internet port; Tailscale `serve` only (never `funnel`).
- Bearer token required for every request, even inside the tailnet.
- OpenRouter key only in `/etc/routewise/env`; vendor logins only in the service user's home.
- Claude worker permissions scoped to what you accept the service user can do.
- `fallback_free_only` on, so failover never spends paid API credit silently.
- Back up `var/routes.json` before edits; the service reads it at start.

**Prompt data:** the first 4,000 characters of each new prompt go to the routing decision model (OpenRouter `typesafe/jev-1.13` by default); the full conversation goes to the provider that serves the turn. Don't use `auto` for confidential prompts.

---

## Troubleshooting

| Symptom | Cause | Fix |
|---|---|---|
| `403 loopback host required` from a remote client | Host not in `allowed_hosts`, or not HTTPS on 443 | Add the exact tailnet DNS name, restart the service |
| `401` on every request | Wrong or newline-terminated token file | Rewrite the token file without a trailing newline |
| Log: `Subscription openai-codex failed … degrading to budget route` | Codex not logged in or usage limit reached | `codex login status`; wait for the reset time |
| Go: `This API key can't call models` | Key without inference permission | New key with model access, or Console sign-in (Step 6A) |
| `claude: command not found` in the service | `~/.local/bin` not on the systemd `PATH` | Symlink to `/usr/local/bin/claude` |
| Claude worker reports `status 401` | Claude Code login expired | `claude` → log in again |
| Agent drops long Claude tasks | Non-streaming client | Use streaming (default in Hermes/OpenCode) or raise the client timeout |
| Every answer comes from a `:free` model | All subscriptions failing | Check the ledger `status='error'` rows per provider |
| Service log: `no binary at …/bin/routewise` | Checkout updated but never built, and cargo is not on the service user's `PATH` | Run `scripts/install.sh` as the user that owns the checkout |
| `install.sh`: `no C compiler` | Missing build tools | `sudo apt install build-essential` (Linux) or `xcode-select --install` (macOS) |

---

## Upgrading

One command upgrades any install, including the move from 0.3 (Python) to 0.4+ (Rust):

```bash
cd /opt/routewise        # your checkout
scripts/install.sh --pull
```

It pulls, builds `bin/routewise`, moves state the Python service kept next to its modules into `var/`, removes the old `.venv`/`__pycache__`/pip launcher, restarts the systemd unit or LaunchAgent, waits for `/health` and rolls back to the previous binary if the new one is not healthy. Your `var/`, token, ledger, dashboard accounts and vendor logins are reused as they are. Details, manual steps and the way back to Python: [docs/upgrading.md](docs/upgrading.md).

### From "Jev Auto"

Old names keep working — `JEV_ROUTER_*`/`JEV_AUTO_API_KEY` environment variables, `~/.config/jev-router`, `jev-auto-token`, `jev-auto-usage.sqlite3` and the `X-Jev-Session` / `X-Jev-Turn` headers are read when the new ones are absent.

---

## FAQ

**Is this an OpenAI-compatible proxy?**
Yes. Routewise serves `/v1/chat/completions` (streaming and tool calls) and authenticated `/v1/models`. Send the Routewise client bearer; anonymous model discovery returns `401`. With inherited access the unfiltered list includes legacy `auto` and may include enabled `auto-*` profiles and eligible direct `provider/model` IDs, subject to the effective capability matrix, readiness and catalog policy. The `?provider=openrouter` filter excludes `auto` and all profiles. Visibility is not a lasting entitlement. `auto` uses legacy automatic routing; an exact advertised direct ID selects that provider/model for one attempt and does not fall back. See [model discovery and direct chat](docs/orchestration-catalog.md).

**Can I use my Claude subscription as a normal model through the router?**
No. Routewise does not reuse Claude subscription credentials as an API. It runs the official Claude Code CLI as a worker that completes tasks with its own tools and returns a report.

**What happens when a subscription runs out?**
The request fails over to the next subscription, then to OpenRouter. The exhausted credential is skipped until its reported reset time.

**Do clients need the subscription logins?**
No. Clients only need the Routewise URL and bearer token; all subscriptions stay on the server.

**Does it work without Tailscale?**
Routewise only accepts allow-listed HTTPS DNS names on port 443 besides loopback. Any TLS reverse proxy that presents such a name works, but Tailscale is the tested, zero-open-port setup.

**Which data leaves the server?**
The first 4,000 characters of new prompts go to the routing decision model; the full conversation goes to whichever provider serves the turn. The usage ledger stores metadata only, never prompt text.

---

## License

MIT. See [LICENSE](LICENSE).

---

**Routewise** — self-hosted LLM router • OpenAI-compatible proxy • Codex • Claude Code • OpenCode Go • OpenRouter fallback • Tailscale private serving • Hermes Agent • OpenCode
