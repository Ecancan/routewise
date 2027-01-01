# Agent installation guide

These instructions are for an AI coding agent or an operator installing Routewise. The server is a local OpenAI-compatible Chat Completions endpoint, built as one Rust binary. Unfiltered model discovery always includes `auto` (the legacy router alias) and may also list eligible direct `provider/model` IDs and enabled `auto-*` profiles. `auto` is not a guarantee of a particular upstream model.

## 1. Read before changing the machine

1. Read `README.md`, `Cargo.toml`, `src/persistence/paths.rs`, `src/cli/install.rs`, `src/application/proxy.rs`, `scripts/install.sh` and `data/routes.example.json`.
2. Inspect `git status --short`. Do not overwrite unrelated user changes.
3. Confirm Git, `curl` and a C compiler are available (`cc --version`; Debian/Ubuntu `build-essential`, macOS `xcode-select --install`). Rust 1.80+ is needed to build; `scripts/install.sh` installs it with rustup when `cargo` is missing. Ask before letting it install a toolchain on a machine you do not own (`--no-rustup` refuses instead).
4. Routewise runs on its own; no Hermes or OpenCode install is needed. Authenticate the upstream providers you want with their own CLIs (`codex login`, `claude auth login`, OpenCode Console) and/or give API keys (`OPENROUTER_API_KEY`, `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`). Run `routewise doctor` to see what is usable. See `docs/standalone.md`. The subscription route needs at least one usable upstream; OpenRouter's Jev Decisions API needs an OpenRouter key (or a `decision_backends` chat model). Do not assume that a checked-in route is a credential.
5. Get permission before editing a real Hermes/OpenCode configuration or replacing a running service. Test first with an isolated `HERMES_HOME` and `ROUTEWISE_VAR_DIR`.

**Never print, commit, copy, or expose credentials, OAuth tokens, bearer tokens, `.env`, or machine-specific routing policy.** `routewise setup-token` creates `$HERMES_HOME/routewise-token` with mode 0600. Pass secrets through the existing secret store or environment; do not insert a token into a shell command, prompt, or documentation.

## 2. Install a clean checkout

Run from a directory the current user owns:

```sh
git clone https://github.com/Ecancan/routewise.git
cd routewise
scripts/install.sh --no-restart   # toolchain check, cargo build --release --locked, bin/routewise
cargo test --locked
```

`scripts/install.sh` puts the binary at `bin/routewise` and links `~/.local/bin/routewise` to it. There is no Python runtime and no virtualenv.

If `var/routes.json` is absent, the shipped `data/routes.example.json` is used. To make a persistent, machine-specific policy:

```sh
mkdir -p var
cp data/routes.example.json var/routes.json
```

Review this file before serving. Its defaults enable the `subscription_pool` routing mode, not just the simple three-route selector. Keep `premium_enabled: false` unless the user explicitly permits premium spending (price caps lifted, metered direct OpenRouter IDs). `budget_enabled` weights decisions toward the cheapest adequate model; both off keeps quality first. Configure only providers that `routewise doctor` reports as ready.

## 3. Upgrading an existing install (including 0.3 Python → Rust)

Use the bundled tool; do not hand-migrate:

```sh
scripts/install.sh --pull
```

It pulls, builds, keeps every state file, moves pre-0.4 files from `src/routewise/` into `var/`, removes the old `.venv`/`__pycache__`/pip launcher, restarts the systemd unit or LaunchAgent, health-checks and rolls back to `bin/routewise.prev` on failure. Report its output. Read `docs/upgrading.md` before upgrading a machine whose service does not start `scripts/serve.sh` or uses a non-default service name (`--service NAME`) or port (`--port N`).

## 4. Register the client without changing its default model

The Hermes integration installer requires a full checkout because it copies the plugin from `integrations/hermes/routewise/` (a Hermes plugin; Hermes loads it in its own Python, the router does not use Python).

```sh
routewise install --hermes
# Optional, only when OpenCode integration is requested:
# routewise install --opencode
```

For Hermes this:
- initializes the private server file without changing `.env`; set `ROUTEWISE_API_KEY` to a managed key separately;
- installs the `routewise` provider plugin;
- registers the **`hermes-auto` alias**, with provider `routewise` and model `auto`.

The installer deliberately does **not** change the default provider/model. Start/restart the Hermes process as appropriate after installing the plugin, then select `/model hermes-auto`. This is different from choosing Hermes's built-in `auto` provider. A clean-install smoke test should show the selected provider as `routewise`.

For unattended CLI testing, an explicit temporary endpoint can be supplied without changing the default:

```sh
hermes chat --provider routewise --base-url http://127.0.0.1:8766/v1 -m auto -q 'Reply OK.'
```

Use an isolated Hermes configuration and test instance for this check. Do not use a second agent/provider as a silent fallback when the requested test is specifically `routewise/auto`.

## 5. Start the router

Foreground (stop with Ctrl-C):

```sh
scripts/serve.sh
```

It listens on `127.0.0.1:8766`; `scripts/serve.sh --port <PORT>` selects another port for an isolated test (also use the matching client `base_url`). `serve.sh` rebuilds `bin/routewise` first when it is missing or older than the checkout.

For an existing login session on macOS, put the checkout at `~/routewise` (or edit the paths in `deploy/com.local.routewise.plist.template`), then run `deploy/activate-launchagent.sh` from the user's own terminal. On Linux, review `deploy/routewise.service` (user unit) or `deploy/routewise-server.service` (system unit) and adapt paths to the machine before installing it. Every supervisor must start `scripts/serve.sh`. Do not blindly install a second service on a machine where port 8766 is already occupied.

Both model discovery and chat require the Routewise client bearer; an anonymous request to `/v1/models` returns `401`. Supply `ROUTEWISE_API_KEY` through your existing secret environment rather than pasting a real token into a command. This loopback example passes the header via stdin, not process arguments (curl 7.55.0 or later):

```sh
curl --disable --fail --noproxy '*' --header @- http://127.0.0.1:8766/v1/models <<EOF
Authorization: Bearer ${ROUTEWISE_API_KEY:?Set the Routewise client bearer}
EOF
```

The unfiltered response lists `auto`, enabled profiles, and only direct targets currently eligible under the effective capability matrix, credentials/readiness, and catalog policy. The `?provider=openrouter` filter excludes `auto` and all profiles. Listing a direct model is visibility, not a promise of continuing entitlement. Use an exact advertised `provider/model` ID in a chat request for direct routing; that request uses one provider/attempt and does not fall back. `auto` instead uses legacy automatic routing and may choose a different upstream. See `docs/orchestration-catalog.md` for filters and policy details.

Verify separately:
- `curl --fail http://127.0.0.1:8766/health` — server process is healthy.
- authenticated `GET /v1/models` — model listing is available (anonymous access should return `401`).
- `hermes chat` using `hermes-auto`/`auto`, and an actual completion — end-to-end routing works.

A healthy HTTP endpoint, a `200 /v1/models`, or passing unit tests alone does **not** prove that upstream inference works.

## 6. Isolated smoke test

Use a fresh temporary directory, not the user's live configuration. Give the test server its own port and `ROUTEWISE_VAR_DIR`; isolate `HERMES_HOME` unless a deliberately approved live-upstream test is needed. Initialize its local token with `HERMES_HOME=<test-home> bin/routewise setup-token` before starting the test server. A noninteractive authenticated Chat Completions test should use an active Client or Shared key issued by the test dashboard, never the installation file. Check HTTP status, returned content, and logs without logging authorization headers.

Before finishing an installation, report which of these were actually exercised:
- clean checkout and `scripts/install.sh` build;
- unit tests (`cargo test --locked`);
- provider registration;
- service health;
- an authenticated completion using the selected `auto` route;
- persistence across service restart, if the supervisor was installed.

## 7. Configuration, safety, and troubleshooting

- Machine configuration is in `var/routes.json` by default. `ROUTEWISE_CONFIG`, `ROUTEWISE_VAR_DIR`, `ROUTEWISE_MATRIX`, `ROUTEWISE_STATE`, `ROUTEWISE_ROOT` and `HERMES_HOME` override paths; consult `src/persistence/paths.rs` for the complete mapping.
- Do not expose the listener beyond loopback. Authentication protects the local API but does not make remote exposure safe.
- Auto routing sends up to the first 4,000 characters of each new user message to the routing decision backend. The default example includes OpenRouter Jev. Do not use Auto for confidential prompts without reviewing this behavior and the configured decision backends.
- **Missing credential / auth failure:** inspect non-secret provider status with `hermes auth list`; sign in using the provider's documented authentication flow. Never paste a credential into the repo.
- **Address already in use:** identify the existing listener; test on a different port rather than killing an unknown service.
- **Hermes cannot connect:** ensure the supervised server uses the same port as the provider's `base_url`, and restart/reload Hermes after adding the plugin.
- **`No eligible models` / missing matrix:** generate the machine-specific capability matrix with `routewise build-matrix` only after setting up its expected policy and inputs; do not commit generated `var/` artifacts.
- **Build fails:** `scripts/install.sh` names the missing piece (C compiler, Rust version). Fix that; do not edit `Cargo.lock` by hand or drop `--locked`.
- **Upstream quota failure:** the proxy can mark credentials temporarily unavailable and try configured failover. Inspect logs without dumping secrets.
- **Tests fail after modifying code:** run `cargo test --locked` and report the actual failure. Do not change tests merely to hide a behavior regression.

## 8. Contribution rules for agents

- Keep implementation in `src/` (Rust). There is no Python in the router; only `integrations/hermes/` is Python because Hermes plugins must be.
- Put new on-disk path logic in `src/persistence/paths.rs`, not scattered through modules.
- Preserve the client-facing model `auto`, loopback binding, bearer authentication, and opt-in premium spending (and the opt-in `budget_enabled` weighting).
- Keep on-disk formats (ledger schema, `var/` files, dashboard users file) backward compatible; existing installs upgrade in place.
- Add tests for behavior changes. Do not commit credentials, `.env`, tokens, SQLite ledgers, session state, generated matrices, `var/`, `bin/` or `target/` contents.
- Dashboard changes: rebuild with `npm run build` in `dashboard/` and commit `data/dashboard/`.
- Do not claim a live integration was tested when only unit tests ran. Distinguish a test instance from the production service and never restart/replace production merely to make a smoke test convenient.
