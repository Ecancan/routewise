---
title: "Self-Hosted LLM Router Setup: Connect Codex, Claude Code and OpenCode Go Subscriptions to One OpenAI-Compatible Endpoint"
description: "Step-by-step guide to running Routewise on a Linux server: sign in to ChatGPT Codex, Claude Code and OpenCode Go subscriptions, add OpenRouter, publish the router privately with Tailscale and connect Hermes Agent or OpenCode as a remote model provider."
keywords: [self-hosted llm router, openai compatible proxy, codex subscription, claude code subscription, opencode go, openrouter fallback, tailscale serve, hermes agent provider, opencode custom provider, ai coding agent router]
---

# Self-Hosted LLM Router Setup: Codex, Claude Code and OpenCode Go Subscriptions Behind One Endpoint

**Routewise** is a self-hosted, OpenAI-compatible LLM router. Your coding agents (Hermes Agent, OpenCode, or any
OpenAI-compatible client) can use the legacy `auto` model. Authenticated model discovery may also list
enabled profiles and eligible direct `provider/model` targets; see [model discovery and direct chat](../orchestration-catalog.md).
For every new prompt sent to `auto`, Routewise classifies the
task and sends it to the best available **subscription** you already pay for — ChatGPT **Codex**,
**Claude Code** or **OpenCode Go** — and falls back to **OpenRouter** (including free models) when a
subscription is rate-limited or unavailable.

This guide installs Routewise on one Linux server, connects every subscription **on that server**, and
exposes it **privately over Tailscale** so all your machines share one router. Follow the steps in order;
each step ends with a check you should see pass before moving on.

> **Time:** about 45 minutes. **Result:** `https://<router-host>.<tailnet>.ts.net/v1` serving model `auto`,
> reachable only from your tailnet, protected by a bearer token.

## Contents

1. [How it works](#how-it-works)
2. [Requirements](#requirements)
3. [Step 1 — Prepare the server](#step-1--prepare-the-server)
4. [Step 2 — Install Routewise](#step-2--install-routewise)
5. [Step 3 — Create the routing config](#step-3--create-the-routing-config)
6. [Step 4 — Add the OpenRouter API key (fallback and routing decisions)](#step-4--add-the-openrouter-api-key)
7. [Step 5 — Connect the ChatGPT Codex subscription](#step-5--connect-the-chatgpt-codex-subscription)
8. [Step 6 — Connect the OpenCode Go subscription](#step-6--connect-the-opencode-go-subscription)
9. [Step 7 — Connect Claude Code as a worker](#step-7--connect-claude-code-as-a-worker)
10. [Step 8 — Run Routewise as a systemd service](#step-8--run-routewise-as-a-systemd-service)
11. [Step 9 — Publish privately with Tailscale](#step-9--publish-privately-with-tailscale)
12. [Step 10 — Connect Hermes Agent and OpenCode](#step-10--connect-hermes-agent-and-opencode)
13. [Step 11 — Verify every subscription end to end](#step-11--verify-every-subscription-end-to-end)
14. [Troubleshooting](#troubleshooting)
15. [Security checklist](#security-checklist)
16. [FAQ](#faq)

## How it works

```
Hermes / OpenCode / any OpenAI client
        │  model: auto  (HTTPS, tailnet only, bearer token)
        ▼
tailscale serve :443  ──►  Routewise 127.0.0.1:8766
                               │ 1. classify the prompt (workload, difficulty)
                               │ 2. pick a subscription that still has quota
                               ▼
   ┌──────────────┬────────────────┬──────────────────┬──────────────────────────┐
   │ Codex (CLI   │ OpenCode Go    │ Claude Code      │ OpenRouter               │
   │ app-server)  │ (API key or    │ (worker: runs    │ (budget / verified-free  │
   │              │ Console login) │ its own tools)   │ fallback)                │
   └──────────────┴────────────────┴──────────────────┴──────────────────────────┘
```

- **Subscriptions are signed in on the server**, with each vendor's own CLI. Clients never receive those
  credentials; they only hold a Routewise bearer token.
- **Quota-aware failover:** if a subscription returns a limit or auth error, the next candidate is tried,
  then OpenRouter. With `fallback_free_only`, the fallback uses only models whose live price is zero.
- **Claude Code is a worker, not a model API.** Routewise runs the official `claude` binary, which uses its
  own tools in a workspace and returns a report. The calling agent reviews it, and the next prompt is routed
  again (it may resume the same Claude session or go to another provider).
- **Privacy:** the first 4,000 characters of each new prompt go to the routing decision model
  (OpenRouter `typesafe/jev-1.13` by default). Do not use `auto` for confidential prompts.

## Requirements

### Server

| Requirement | Minimum | Notes |
|---|---|---|
| OS | Debian 12/13 or Ubuntu 22.04+ | Any systemd Linux works; a small VM or LXC is enough |
| CPU / RAM / disk | 2 vCPU, 2 GiB RAM, 20 GiB | Claude Code worker tasks need the RAM |
| Rust toolchain | 1.80+ | Build only; `scripts/install.sh` installs it with rustup when missing |
| C compiler | any | Build only, for the bundled SQLite (`build-essential`) |
| Node.js | 22+ | For the Claude Code and OpenCode Console CLIs |
| Network | Outbound HTTPS | No inbound ports are opened |
| Tailscale | Installed and logged in | Used for private HTTPS access |

### Subscriptions and keys

| Provider | What you need | How it is used | Required? |
|---|---|---|---|
| OpenRouter | API key (`sk-or-…`) with a small credit balance | Routing decisions, budget fallback, free-model fallback | **Yes** |
| ChatGPT Codex | ChatGPT plan that includes Codex | `codex` CLI device login on the server | Optional |
| OpenCode Go | OpenCode Go plan | Go API key **with model access**, or an OpenCode Console sign-in | Optional |
| Claude Code | Claude Pro/Max plan | Official `claude` CLI signed in on the server, used as a worker | Optional |

At least one subscription is recommended; without any, Routewise still works on OpenRouter alone.

## Step 1 — Prepare the server

Create a dedicated service user and install the base packages:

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

## Step 2 — Install Routewise

```bash
sudo mkdir -p /opt/routewise && sudo chown routewise: /opt/routewise
sudo -iu routewise
git clone https://github.com/Ecancan/routewise.git /opt/routewise
cd /opt/routewise
scripts/install.sh --no-restart        # Rust toolchain (rustup, if missing) + release build into bin/
cargo test --locked                     # optional: the unit tests
```

> Install from the Git repository. An unrelated package named `routewise` exists on PyPI; it is not
> this project. Upgrading a 0.3 (Python) install instead? Follow [docs/upgrading.md](../upgrading.md).

**Check:** `bin/routewise version` prints `routewise 0.4.0` or newer.

## Step 3 — Create the routing config

Copy the shipped example into the machine-local `var/` directory (git-ignored):

```bash
mkdir -p var
cp data/routes.example.json var/routes.json
```

Edit `var/routes.json`. The settings that matter for a server install:

```json
{
  "routing_mode": "legacy",
  "fallback_free_only": true,
  "premium_enabled": false,
  "routes": {
    "subscription": [
      {"provider": "openai-codex", "model": "<codex model from `codex` /model>", "credential": "openai-codex"},
      {"provider": "opencode-go",  "model": "glm-5.3-flash",                  "credential": "opencode-go"}
    ]
  },
  "allowed_hosts": ["<router-host>.<tailnet>.ts.net"]
}
```

- `subscription` is a **priority-ordered** failover list. Use model IDs your account really has; never
  guess them.
- `fallback_free_only: true` means "when every subscription fails, use only verified zero-price
  OpenRouter models, never a paid one". Otherwise the metered OpenRouter fallback selects its model
  from the live catalog: `budget_enabled: true` favors the cheapest adequate model, while
  `premium_enabled: true` lifts the price caps.
- `allowed_hosts` is filled in at [Step 9](#step-9--publish-privately-with-tailscale).

Initialize the private server file (mode `0600`). Keep it on upgrades. It is not a client key and grants no HTTP access:

```bash
bin/routewise setup-token
```

**Check:** `ls -l ~/.config/routewise/` shows `routewise-token` with `-rw-------`.

## Step 4 — Add the OpenRouter API key

The key lives in a root-owned environment file read by systemd, never in the repository:

```bash
sudo install -d -m 0750 /etc/routewise
sudo install -m 0640 -o root -g routewise /dev/null /etc/routewise/env
sudoedit /etc/routewise/env       # add one line: OPENROUTER_API_KEY=sk-or-...
```

**Check:** `sudo grep -c '^OPENROUTER_API_KEY=' /etc/routewise/env` prints `1`.

Add `ROUTEWISE_DASHBOARD_EMAIL=<you@example.com>` to the same file. On first start the router
creates that dashboard account with the password `routewise` and asks for a new one after the first
sign-in. To choose the initial password instead, also set `ROUTEWISE_DASHBOARD_PASSWORD`, or run
`routewise dashboard-user set-password <you@example.com>` as the service user.

## Step 5 — Connect the ChatGPT Codex subscription

Requirements: a ChatGPT plan with Codex access. Routewise talks to the official `codex` CLI
(`codex app-server`), so the login is the CLI's own.

```bash
sudo npm install -g @openai/codex
sudo -iu routewise codex login --device-auth
```

Open the printed URL on any device, sign in with your ChatGPT account and enter the one-time code.

```bash
sudo -iu routewise codex login status    # "Logged in using ChatGPT"
```

Pick the model ID your account offers (`codex` → `/model`) and put it in `routes.subscription`.

**Check:** `Logged in using ChatGPT`. A usage-limit message later is normal — Routewise then fails over and
retries Codex after the reset time it reports.

## Step 6 — Connect the OpenCode Go subscription

Requirements: an active OpenCode Go plan. Routewise accepts **either** credential below and tries them in
this order, skipping one that is refused (401/403) for an hour.

### Option A — OpenCode Console sign-in (recommended)

```bash
sudo npm install -g @opencode/console
sudo -iu routewise opencode-console login     # device code; pick the workspace that owns the Go plan
sudo -iu routewise opencode-console token --json >/dev/null && echo OK
```

### Option B — Go API key

```bash
sudo -iu routewise opencode auth login -p opencode-go   # paste the key in the prompt, not in a chat
```

The key must have **model access**. A key that can read usage but returns
`403 permission_error: This API key can't call models` cannot run inference — create a new key in the
workspace that owns the Go plan, or use Option A.

**Billing guard:** every Go response must report `billing_source: go`. Responses billed to balance or BYOK
are rejected, so an Extra Usage setting can never silently charge you.

**Check:** `opencode run -m opencode-go/glm-5.3-flash "Reply OK"` (as the `routewise` user) answers.

## Step 7 — Connect Claude Code as a worker

Requirements: a Claude Pro or Max plan and the official Claude Code CLI. Routewise never reads or forwards
Claude credentials; it only starts the signed-in `claude` binary.

```bash
sudo -iu routewise bash -c 'curl -fsSL https://claude.ai/install.sh | bash'
sudo ln -sf /home/routewise/.local/bin/claude /usr/local/bin/claude   # systemd does not load ~/.local/bin
sudo -iu routewise claude          # choose "Claude account with subscription", finish the browser login, then /exit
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

- **Which prompts go to Claude:** coding and agentic tasks of medium difficulty or harder. Everything else
  stays on Codex / Go / OpenRouter.
- **Full access** (`"permission_mode": "bypassPermissions"`, empty tool lists) lets Claude do anything the
  service user can. Only use it on a dedicated VM and never give that user passwordless `sudo` unless you
  accept that.
- **Long tasks:** for streaming clients Routewise sends a heartbeat every 15 s while Claude works, so
  agents do not drop the connection. If a client disconnects anyway, the task finishes and an identical
  retry receives the stored answer (kept 6 h) instead of running Claude again.

**Check:** `echo "Reply exactly OK" | sudo -iu routewise claude -p --output-format json` returns
`"is_error":false`.

## Step 8 — Run Routewise as a systemd service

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

`Restart=always` matters: it also restarts the router after a stray signal, not only after a crash.
`scripts/serve.sh` runs `bin/routewise` and rebuilds it first when it is missing or older than the
checkout, so this unit stays the same across upgrades (`scripts/install.sh --pull`).

**Check:** `/health` returns `{"status": "ok", ...}` and `systemctl is-active routewise` prints `active`.

## Step 9 — Publish privately with Tailscale

Routewise always listens on `127.0.0.1` and accepts remote requests only on an allow-listed **HTTPS DNS
name on port 443**. Tailscale provides exactly that, without opening a port:

```bash
sudo -iu routewise tailscale serve --bg --https=443 http://127.0.0.1:8766
tailscale status --self --json | jq -r '.Self.DNSName | rtrimstr(".")'
```

Put that DNS name in `allowed_hosts` in `var/routes.json`, then restart (the config is read at start):

```bash
sudo systemctl restart routewise
```

**Check:** from another tailnet machine, `curl https://<router-host>.<tailnet>.ts.net/health` answers, and a
completion **without** the bearer token returns `401`.

## Step 10 — Connect Hermes Agent and OpenCode

Sign in to **API Keys** (`/dashboard#/api-keys`) as administrator. Issue a Client key per installation (or an intentional Shared key), set model permissions and save the one-time value privately. For `auto`, grant the alias and allowed concrete targets, or explicitly inherit router access. Keep file-based keys at mode `0600` without a trailing newline. Never distribute `routewise-token`.

### Hermes Agent

Create `~/.hermes/plugins/model-providers/routewise-remote/plugin.yaml`:

```yaml
name: routewise-remote
kind: model-provider
version: 0.1.0
description: Routewise over Tailscale; keeps auto visible.
```

and `~/.hermes/plugins/model-providers/routewise-remote/__init__.py`:

```python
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

**Usage command (optional):** copy `integrations/hermes/routewise-status/` to
`~/.hermes/plugins/routewise-status/`, set `ROUTEWISE_STATUS_URL=https://<router-host>.<tailnet>.ts.net` in
`~/.hermes/.env`, run `hermes plugins enable routewise-status`, and use `/routewise` (last 24 h per
provider + quota windows), `/routewise 7d`, `/routewise models` or `/routewise limits`. It reads the
token-protected `/api/usage` and `/api/limits` endpoints and never calls a model.

### OpenCode

Add a provider to `~/.config/opencode/opencode.json` (OpenCode 2.4+):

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

[Existing installations: opt in to image input](../../integrations/vision.md).

Run `opencode models | grep routewise` and select `routewise/auto`.

**Check:** both clients list the `auto` model under Routewise.

## Step 11 — Verify every subscription end to end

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

| Subscription | Prompt that reaches it | Expect in the ledger |
|---|---|---|
| Codex | short coding question | `openai-codex … complete` |
| OpenCode Go | same, while Codex is limited | `opencode-go … complete`, reason `failover_from_openai-codex` |
| Claude Code | multi-step coding task ("create X, add tests, run them") | `claude-code … complete`, reason `claude_worker_delegate` |
| OpenRouter | everything else / all subscriptions limited | `openrouter … :free complete` |

Also confirm from Hermes: `hermes chat -m routewise -q 'Reply exactly OK' -Q`.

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

## Security checklist

- Router bound to `127.0.0.1`; no LAN or internet port; Tailscale `serve` only (never `funnel`).
- Bearer token required for every request, even inside the tailnet.
- OpenRouter key only in `/etc/routewise/env`; vendor logins only in the service user's home.
- Claude worker permissions scoped to what you accept the service user can do.
- `fallback_free_only` on, so failover never spends paid API credit silently.
- Back up `var/routes.json` before edits; the service reads it at start.

## FAQ

**Is this an OpenAI-compatible proxy?**
Yes. Routewise serves `/v1/chat/completions` (streaming and tool calls) and authenticated `/v1/models`.
Send the Routewise client bearer; anonymous model discovery returns `401`. With inherited access the unfiltered list includes
legacy `auto` and may include enabled `auto-*` profiles and eligible direct `provider/model` IDs,
subject to the effective capability matrix, readiness and catalog policy. The `?provider=openrouter`
filter excludes `auto` and all profiles. Visibility is not a lasting
entitlement. `auto` uses legacy automatic routing; an exact advertised direct ID selects that
provider/model for one attempt and does not fall back. See [model discovery and direct chat](../orchestration-catalog.md).

**Can I use my Claude subscription as a normal model through the router?**
No. Routewise does not reuse Claude subscription credentials as an API. It runs the official Claude Code
CLI as a worker that completes tasks with its own tools and returns a report.

**What happens when a subscription runs out?**
The request fails over to the next subscription, then to OpenRouter. The exhausted credential is skipped
until its reported reset time.

**Do clients need the subscription logins?**
No. Clients only need the Routewise URL and bearer token; all subscriptions stay on the server.

**Does it work without Tailscale?**
Routewise only accepts allow-listed HTTPS DNS names on port 443 besides loopback. Any TLS reverse proxy
that presents such a name works, but Tailscale is the tested, zero-open-port setup.

**Which data leaves the server?**
The first 4,000 characters of new prompts go to the routing decision model; the full conversation goes to
whichever provider serves the turn. The usage ledger stores metadata only, never prompt text.
