# Upgrading Routewise

**Client migration required:** Keep the private server token file, but replace old bearers on each client (including local and SSH-launched ACP adapters) with active Client or Shared keys from **API Keys**. Explicitly grant models, agents and workflows as needed. Neither the installation file nor environment bindings authorize requests. `setup-token` no longer populates `.env`.

Every install is a Git checkout started through `scripts/serve.sh`. Upgrades keep the service
definition, `var/`, the bearer token, usage history, dashboard accounts and vendor logins.
See the migration notes below for any on-disk format changes.

## The one command

```bash
cd /opt/routewise            # or ~/routewise, ~/Projects/routewise: wherever your checkout is
scripts/install.sh --pull
```

Run it as the user that owns the checkout (it uses `sudo` only to restart a system-wide systemd
unit). It:

1. `git pull --ff-only`;
2. makes sure a C compiler and Rust 1.80+ exist, installing Rust with rustup (minimal profile,
   into `~/.cargo` and `~/.rustup`) when `cargo` is missing; `--no-rustup` refuses instead;
3. `cargo build --release --locked`, then swaps the result into `bin/routewise`, keeping the
   previous binary as `bin/routewise.prev`;
4. migrates leftovers of a 0.3 (Python) install (below);
5. restarts the systemd unit `routewise` (system or `--user`) or the LaunchAgent
   `com.local.routewise` (`--service NAME` for another name), waits for `/health` on port 8766
   (`--port N`), and **rolls back to `bin/routewise.prev`** if the new binary is not healthy.

Re-running it is safe. `--no-restart` builds and migrates without touching the running service.

Plain `git pull` followed by a service restart also works: `scripts/serve.sh` notices that
`bin/routewise` is missing or older than the checkout and rebuilds it before starting. That path
has no health check or rollback, and needs `cargo` on the service user's `PATH` (`~/.cargo/bin`
is added automatically), so prefer `scripts/install.sh`.

## Orchestration upgrade and rollback

Before upgrading an instance that already uses Orchestration, pause writes and take consistent
backups of the active routes JSON, the usage ledger (`routewise-usage.sqlite3`), and the private
workflow store (`routewise-dag.sqlite3`), if present. Protect these backups like the originals.
The update keeps existing records and IDs, but can migrate schema names in place; see
[Orchestration control compatibility](orchestration-control-api.md). The installer's automatic
rollback only switches binaries. It does not reverse state migrations. If you must run a
pre-migration binary, keep a separate copy of the upgraded state (including any new writes)
and restore the pre-upgrade state together with the old binary before reopening traffic.

## From 0.3 (Python) to 0.4+ (Rust)

0.4 removed the Python service; the router is a single native binary with the same HTTP API,
CLI commands, configuration and on-disk state. Nothing has to be exported or converted:

| Kept as is | Where |
|---|---|
| routing policy, capability matrix, dashboard label | `var/` (or `ROUTEWISE_VAR_DIR`) |
| bearer token, usage ledger, dashboard accounts | `$HERMES_HOME` or `~/.config/routewise` |
| worker sessions, Claude limits | `var/` |
| Codex / Claude Code / OpenCode logins | the service user's home |
| systemd unit / LaunchAgent | unchanged: they already run `scripts/serve.sh` |
| `ROUTEWISE_*` / `JEV_*` environment variables, `/etc/routewise/env` | unchanged |

What `scripts/install.sh` cleans up from the Python era:

- `routes.json`, `capability_matrix.{json,md}` and `dashboard-host.json` left next to the old
  modules in `src/routewise/` move to `var/` (an existing `var/` file wins; the old copy is kept
  and reported);
- `src/routewise/` (only `__pycache__` remains after the pull), `.venv/`, `*.egg-info`,
  `.pytest_cache/`;
- a pip-generated `~/.local/bin/routewise` launcher is replaced by a link to `bin/routewise`
  (backup: `routewise.python-bak`);
- the transition drop-in `routewise.service.d/*.conf` that pointed systemd at
  `rust/target/release/routewise`, and the untracked `rust/` build directory.

Things that changed for operators:

| 0.3 (Python) | 0.4+ (Rust) |
|---|---|
| `python -m routewise.setup_token` | `routewise setup-token` |
| `python scripts/build_matrix.py` | `routewise build-matrix` |
| `python -m routewise.evolution.importer` | `routewise import-outcomes` |
| `python scripts/launch_opencode.py` | `scripts/launch_opencode.sh` |
| `pip install -e '.[dev]'` + `pytest` | `scripts/install.sh` + `cargo test` |
| `ROUTEWISE_PYTHON`, `ROUTEWISE_USE_HERMES`, `serve.sh --print-python` | gone (no interpreter) |
| `src/routewise/data/` | `data/` |

The OpenCode plugin now runs `bin/routewise route` instead of `python3 -m routewise route`; reload
OpenCode after upgrading if you use it. The Hermes provider plugin is unchanged (it is a Hermes
plugin, loaded by Hermes); re-running `routewise install --hermes` is not required.

### A custom service definition

`scripts/install.sh` warns when the unit's `ExecStart` does not run `scripts/serve.sh`. A unit that
ran `python -m routewise` directly must be changed to:

```ini
ExecStart=/bin/sh /opt/routewise/scripts/serve.sh
```

then `sudo systemctl daemon-reload && sudo systemctl restart routewise`.

### Verify

```bash
curl -s http://127.0.0.1:8766/health
bin/routewise version
ps -o cmd= -p "$(systemctl show -p MainPID --value routewise)"   # .../bin/routewise, not python
```

Then send one real `auto` completion from a client and open the dashboard with an existing account.

### Going back to Python

The last Python release is tagged `v0.3.0`. Your state is compatible in both directions.

```bash
git checkout v0.3.0
python3 -m venv .venv && .venv/bin/pip install -e .
sudo systemctl restart routewise     # serve.sh of v0.3.0 starts Python again
```

`git checkout main && scripts/install.sh` returns to Rust.
