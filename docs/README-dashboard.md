# Dashboard and system management

Open `http://127.0.0.1:8766/dashboard` (or the router's allow-listed HTTPS name) while the router is running.

**Accounts, not the token.** People sign in with an e-mail and password. The private server file (`routewise-token`) grants no HTTP access. Issue managed Client or Shared keys in API Keys for Hermes, OpenCode, ACP and status clients. Overview, Activity and Limits are readable without signing in; everything that changes the router needs an account.

- **First start.** When `<state dir>/dashboard-users.json` does not exist, the router seeds one account from `ROUTEWISE_DASHBOARD_EMAIL` (default `admin@routewise.local`) and `ROUTEWISE_DASHBOARD_PASSWORD` (default `routewise`). Put the e-mail in the service environment file (for example `/etc/routewise/env`) before the first start. The seeded password is flagged, and the panel keeps asking for a new one until it is changed under **Account**.
- **Storage.** Passwords are PBKDF2-SHA256 (310,000 iterations, per-user salt) in a 0600 file. Sessions are HttpOnly, `SameSite=Strict` cookies (`Secure` on HTTPS) that last 12 hours. Five failed sign-ins for one e-mail, or 30 overall, within five minutes return 429.
- **Password change** signs out the account's other sessions. **Access → Accounts** adds accounts, sets a temporary password (the user must change it) and removes accounts; the last account and your own cannot be removed.
- **Recovery from a terminal:** `routewise dashboard-user list` and `routewise dashboard-user set-password <email>` (prompts, or `--password-stdin`).

The UI is a prebuilt React + TypeScript single-page app, committed under `data/dashboard/` (`index.html` plus hashed `assets/`) and served by the Rust binary: nothing at runtime needs Node, npm, or a build step. If that build is missing, `/dashboard` returns 404.

## Developing the dashboard

The source lives in `dashboard/`, a standalone Vite project with its own `package.json`/lockfile — it is never a runtime dependency of the server.

```sh
cd dashboard
npm ci                 # install devDependencies (React, Vite, Vitest, Playwright, ...)
npm run dev             # local dev server with HMR, proxies nothing: point it at a running router separately
npm run typecheck       # tsc -b --noEmit
npm run lint            # oxlint
npm test                # vitest run: API client, sign-in page, formatting
npm run build            # tsc -b && vite build -> writes data/dashboard/
```

`npm run build` writes straight into the repository's `data/dashboard/`. Commit the resulting `index.html` and `assets/*` alongside the source change: the server reads them from the checkout, so installs need no Node toolchain at all.

No CDN scripts, external fonts, or third-party runtime requests: the CSP is `connect-src 'self'` and the build must stay fully self-contained.

### End-to-end tests

```sh
cd dashboard
npx playwright install chromium   # once, downloads the pinned browser
npm run test:e2e
```

`playwright.config.ts` starts an isolated server through `e2e/fixtures/run_server.mjs` (Node 22.5+ for `node:sqlite`). Run `cargo build --locked --offline` first, then in `dashboard/` run `npm run test:e2e` (set `E2E_BROWSER_CHANNEL=chrome` to use installed Google Chrome). The fixture uses fresh state under `target/`, a real account login and password change for bootstrap, and a loopback-only inference mock. Reserve three consecutive loopback ports starting at `E2E_PORT` (default 18867). The suite covers public aggregates, account-only activity, rejected sign-in, persisted settings, password rotation and idempotent DAG start retries. Full-page screenshots at 1440 and 375px land in `artifacts/e2e/screenshots/` by default; `E2E_ARTIFACTS_DIR` overrides the artifact root.

## What the panel manages

Every key of `routes.json` is editable from the panel; saved changes are validated, written atomically and used from the next request without a restart.

- **Routes and decisions:** routing mode (Subscription pool or Fixed routes), free-only fallback, **Budget route** and **Premium spending** switches (see below), delegation hints, Jev decision model and ordered decision backends, minimum confidence, a searchable **Fixed routes** list shown only in Fixed routes mode (provider and sign-in are filled automatically; the first eligible model in order wins after active pool, capability, availability and quota checks), the **Quick actions** switch and profile picker (which enabled `auto-*` profile pool serves classified quick actions on Auto), and the OpenRouter balance floor. There is no hand-configured budget or premium route: the metered OpenRouter fallback takes its model from the live catalog. **Budget route** (`budget_enabled`) gives quota cost a strong weight in pool ranking and makes the fallback shortlist the cheapest model within 0.25 of the best benchmark score; **Premium spending** (`premium_enabled`) lifts the fallback price caps so quality decides and admits metered direct OpenRouter IDs. With both off, decisions put quality and stability first. `model_selection.budget` still sets the fallback price caps when present. The strict family rule applies in the browser and on the server: Claude ids only via `anthropic`/`claude-code`, GPT ids only via `openai-codex`.
- **Subscription pool:** plans in the pool with credentials and target shares (must add up to 100%), shortlist size, per-plan slots, every scoring weight (`share_alpha`, `limit_used_soft`/`hard`, `limit_alpha`, `pace_alpha`, recency, imputed penalty), cost weight per difficulty, the matrix file and its automatic rebuild age (`matrix_refresh.max_age_seconds`, 0 = off). Empty fields fall back to `pool.DEFAULTS`.
- **Models:** manage Auto aliases and saved active pools in the protected `#/models` workspace. Direct Catalog off disables direct IDs, not eligible Auto profiles. Orchestration uses the same saved profiles for agent assignments and workflows. See [profile setup](orchestration-dashboard.md#manage-an-auto-profile-pool).
- **Claude Code worker:** on/off, workloads, minimum difficulty, permission mode, model, working directory, binary, max turns, timeout, transcript/result size and allowed/blocked tool rules.
- **Integrations:** sign-in state per subscription CLI on the host. Codex (`codex login --device-auth`) and OpenCode Go (`opencode-console login`) can be signed in from the panel: the router runs the device flow in the background and shows the verification link and one-time code. Codex deletes `~/.codex/auth.json` when a new sign-in starts, so the router copies it aside first and restores it if the sign-in is cancelled or fails. Claude Code is signed in on the host with its own CLI. In **Provider API keys**, select **Add API key**, choose a provider and paste the key. New entries default to **Use this key for usage only**. This excludes that key from model requests, not independent subscription sessions. Select **Edit** to switch modes without retyping the key, or paste a replacement. Each provider has one row. This table does not issue Routewise client tokens. OpenRouter keys are verified against `/api/v1/key` and stored in `~/.config/routewise/credentials.json` (0600).
- **Access:** accounts (above) and allowed host names. A remote session may change the host list, but only from a signed-in account, and never in a way that removes the host it is using.
- **System:** machine label, revision, config path, installation fingerprint (never the token), capability matrix age and a **Rebuild now** action.
- **Limits:** live usage windows per subscription from `/api/limits`.
- **Activity:** every decision and model call with the client that sent it. The machine comes from `tailscale whois` on the address `tailscale serve` forwards (`X-Forwarded-For`, trusted only from a loopback peer), so a client cannot name itself on the tailnet path; direct loopback calls show the router's own host name. The harness comes from `X-Routewise-Client: <name>/<version>` or the User-Agent (`opencode/…`, `OpenAI/Python …`, `curl/…`). A clients summary groups calls by machine and harness with the models each used; filters cover machine, harness, provider, kind, status and period. Rows recorded before this feature show as not recorded.
  Hermes uses the plain OpenAI Python SDK, so it shows as `python-openai` until you tag it once per machine: `hermes config set model.default_headers.X-Routewise-Client hermes` (Hermes adds it to every OpenAI-compatible client; other providers ignore it). Running gateways pick it up after a restart. Provider-plugin `default_headers` are not applied on the alias path, so the config setting is the reliable way.

API and subscription identity is derived from the **executed provider**, not a route named `subscription`. Backend inference errors return an HTTP/SSE error and do not silently trigger paid inference failover.

## Serving

`GET /dashboard` serves the React build's `index.html` when `data/dashboard/index.html` exists, with `Cache-Control: no-store` (it names the current hashed asset filenames, so it must always be revalidated) and a tightened CSP (`script-src 'self'`, no `unsafe-inline` for scripts). `GET /dashboard/assets/<file>` serves the matching hashed asset with `Cache-Control: ...immutable` and a strict extension allowlist + MIME map; any traversal attempt, symlink escape, or extension outside the allowlist 404s, the same response a path that simply doesn't exist gets, so a prober learns nothing. `frame-ancestors 'none'`, `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`, the loopback Host check and the foreign-Origin rejection all still apply, same as every other route.

When the build directory is missing (a checkout that skipped `npm run build`), `/dashboard` returns a 404 JSON error. The CI smoke test checks `/dashboard` against the committed build.

## Endpoints

`GET /api/stats` is the public overview: anonymous callers get aggregate data, not log rows. Sign in via `POST /api/session` and sign out via `POST /api/logout`. Configuration, activity, worker and evolution logs, and [Orchestration management](orchestration-control-api.md) require an account session with a changed password; a client bearer cannot access those endpoints. Managed keys can read aggregate usage and public limits, not force a refresh or change operator settings. Loopback Host+port validation (or an exact allow-listed HTTPS name) and foreign-Origin rejection always apply.

- `POST /api/session` — `{ "email", "password" }`; sets the cookie and returns the public profile.
- `POST /api/logout` — ends the current session.
- `GET /api/me` — the signed-in account (`email`, `must_change_password`, timestamps); 401 for bearer-only calls.
- `POST /api/account/password` — `{ "current_password", "new_password" }`; account sessions only.
- `GET /api/users`, `POST /api/users` — `{ "action": "add" | "reset_password" | "remove", "email", "password"? }`; mutations require the instance administrator's account session.
- `GET /api/config`, `POST /api/config` — read or patch any of `routes`, `model_selection`, `decision_model`, `decision_backends`, `premium_enabled`, `budget_enabled`, `quick_action`, `allow_delegation`, `fallback_free_only`, `routing_mode`, `minimum_openrouter_balance_usd`, `min_confidence`, `allowed_hosts`, `pool`, `claude_worker`, `matrix_refresh`.
- `GET /api/system`, `POST /api/system` — instance facts; `{ "machine" }` sets the label.
- `POST /api/matrix/refresh` — start a background capability-matrix rebuild (single-flight).
- `GET /api/integrations/status` — sign-in state per provider, never CLI output or account identifiers.
- `GET|POST /api/integrations/<openai-codex|opencode-go>/device-login` — status, start, or `{ "cancel": true }`.
- `POST /api/integrations/openrouter` — `{ "api_key" }` or `{ "remove": true }`; `POST /api/integrations/openrouter/verify`.
- `GET /api/activity` — account sessions only. Query: `machine`, `harness`, `provider`, `model`, `kind`, `status` (`complete`/`error`), `days` (default 30), `limit` (≤500), `before_id` for older pages; an empty `machine=`/`harness=` selects rows with no client recorded. Returns `events`, `total`, `next_before_id`, `facets` and a per machine/harness/model `clients` summary.
- `GET /api/evolution`, `GET /api/usage` — aggregate reports.

## Usage and privacy

Auto sends up to the first 4,000 characters of a user message to Jev/OpenRouter for decisions. API inference sends the full conversation to OpenRouter. Do not use Auto for confidential prompts.

The ledger under `$HERMES_HOME/routewise-usage.sqlite3` stores metadata, not prompt contents. Existing databases are upgraded additively without deleting rows, and the original positional `ledger.record(..., usage, cost_basis)` calling convention remains supported. Every actual Jev response is accounted for separately, including model-selection calls. OpenRouter SSE requests ask for usage; cost is only reported when supplied by the upstream. Codex has token accounting without an invented dollar cost. The dashboard shows reported spend as an explicit lower bound (unreported subscription calls are excluded from the total, not folded in as zero). Dashboard refresh is every 30 seconds.

## Verification

Server (from the repo root):

```sh
cargo test --locked
```

Frontend (from `dashboard/`): `npm ci`, `npm run typecheck`, `npm run lint`, `npm test`, `npm run build`, then `npm run test:e2e` (see above). CI and local review should treat any regression in any of these as blocking; none of them talk to the real router, a live LaunchAgent, or a real credential store.

## Claude implementation references and local blocker

Official provider: `claude-subscription-directsdk-experimental`; install name `claude-subscription-directsdk`; minimum Hermes `0.21.4`. Reviewed official source commit `72eb3b87215e98d11cecfb26ca95b86be73b32de` at `NousResearch/hermes-official-plugins`, directory `claude-subscription-directsdk`. Its native stream-json implementation has dedicated tool/approval/usage handling and supports only a defined Chat Completions subset (for example `tool_choice=auto`), so a generic subprocess text wrapper would be incorrect.

This machine's PATH Claude Code was `1.0.24` when run with its matching Node directory. It does not expose a real `auth` subcommand; under the ambient Node `26.7.0`, even `claude --help` failed with a TypeError. A compatible native CLI and explicit login are prerequisites before implementing and verifying generic Claude tool-call bridging. No global CLI upgrade, plugin install, harness default change, service restart, or gateway restart was attempted.
