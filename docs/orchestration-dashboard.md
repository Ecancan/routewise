# Orchestration dashboard

Open **Routing → Orchestration** (`/dashboard#/orchestration`) with a signed-in account that has changed its initial password. The panel uses the account session cookie, not an inference bearer. Catalog, profiles, and scheduler policy are readable by signed-in accounts and editable by the instance administrator. Agents, client grants, graphs, run snapshots, and events are account-scoped. Existing links, `/api/orchestration` endpoints, and `orchestration` configuration keys are unchanged.

- **Models:** Open the separate [Models workspace](/dashboard#/models) to manage Direct Catalog, built-in and custom Auto profiles, and their active pools. Agent assignments and workflows stay in Orchestration and use the same saved profiles. Matrix suggestions are not live entitlements. Legacy `auto` remains separately available; a scoped agent requesting `auto` uses its role policy.

- **Agents:** Set role and requested model; edit plain text or Markdown source. A changed rule appends a version. Load an older version as draft and save to restore it as a new version. No HTML from a rule is rendered.
- **Clients:** Enable a registered client, change its agent and orchestration grants, and choose an optional integration type to see the matching setup command. This does not create or reveal credentials, sync or install software, or authorize panel run control. See [client setup](orchestration-clients.md) and [Orchestration control API](orchestration-control-api.md).
- **Workflows:** Create or edit nodes and prerequisite edges. Save before starting a run; the launch form uses the saved definition. If start is uncertain, retry the identical request or check its run ID before starting again. Do not put secrets in inputs or rules.
- **Live runs:** See the execution tree with every dependency listed, selected versus actual model, pinned rule, admission timing, and recorded usage/cost. Change priority or reassign only queued nodes. Cancellation does not recall dispatched requests. DAG nodes use a single attempt with no automatic retry; a restart interrupts unfinished runs rather than replaying them. See [Panel DAG runs](orchestration-runs.md).
- **Scheduler:** Set queue, concurrency, budget and provider limits. Changes take effect on router restart. The administrator sees aggregate live admission counters and cooldowns. These are not vendor subscription balances; missing costs are unreported, not zero.

## Manage an Auto profile pool

In **Models → Auto profiles**, select a profile. **New pool** starts an empty draft; **Customize default** copies the panel's current model suggestions into a new draft without changing the active pool. Name the pool and search for full model IDs to add or remove. Select it under **Draft active pool**, enable the profile if clients should be able to request it, then select **Save profiles**. **Saved active pool** shows the persisted name and member count after saving. Each profile has its own pools and active selection.

Turn **Enable direct catalog** off and save to hide direct IDs from client discovery and reject previously cached direct IDs. This does not disable `auto` or eligible named profiles such as `auto-fast`. The saved allow/deny lists still constrain named profiles, and a profile's active pool cannot widen those lists. The same limits apply when Orchestration runs a named profile.

For a built-in profile, use **Use dynamic default** and save to return to all models eligible at request time. Deleting its active pool and saving does the same. Use **New profile** to create a custom alias with a built-in ranking strategy and a required active pool. Membership never grants provider access or overrides visibility or request requirements. If no member is eligible, the request fails rather than selecting a model outside the pool. Signed-in non-admin accounts can inspect policy but cannot save changes.

## Follow an individual request

Open **Monitor → Live Routing** (`/dashboard#/live-routing`) to follow the latest request or pin one request. The diagram is only on this page and requires an instance administrator session. It shows route, model selection, and fallback reasons when the server records them. Selected models are routing choices; **Actual model** is shown only when observed. The flow includes recent attempts but not prompts, outputs, credentials, or raw session IDs. At most 64 traces are retained in memory; finished traces expire after 30 minutes.

## Isolated verification

With dashboard dependencies and a local Chromium executable already installed:

```sh
(cd dashboard && npm run build && npm run lint && npm test)
cargo build --locked --offline
ROUTEWISE_BROWSER=/path/to/chromium node --test tests/orchestration_control.mjs tests/orchestration_profiles.mjs tests/standalone_smoke.mjs
```

The browser test boots the real dashboard and Rust server against a disposable config, synthetic account, and loopback-only mock upstream. Without `ROUTEWISE_BROWSER` the browser test is skipped; the same command still runs the API tests. It does not use production accounts, credentials, or providers.

With Node 26, the built Rust binary and local Chrome, verify the packaged dashboard, cached-direct rejection, and the upstream selected by the saved pool with Direct Catalog off on both viewports:

```sh
export ROUTEWISE_BIN="$PWD/target/debug/routewise"
(cd dashboard && E2E_BROWSER_CHANNEL=chrome node node_modules/@playwright/test/cli.js test orchestration-profile-runtime)
```
