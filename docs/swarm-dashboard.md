# Swarm dashboard

Open **Routing → Swarm** (`/dashboard#/swarm`) with a signed-in account that has changed its initial password. The panel uses the account session cookie, not an inference bearer. Catalog, profiles, and scheduler policy are readable by signed-in accounts and editable by the instance administrator. Agents, client grants, graphs, run snapshots, and events are account-scoped.

- **Models:** Set direct catalog visibility, an optional allowlist, a denylist, and the seven Auto profiles. The reverse assignment list shows which agent templates request each ID. Matrix suggestions are not live entitlements. Legacy `auto` remains separately available; a scoped agent requesting `auto` uses its role policy.
- **Agents:** Set role and requested model; edit plain text or Markdown source. A changed rule appends a version. Load an older version as draft and save to restore it as a new version. No HTML from a rule is rendered.
- **Clients:** Enable a registered client, change its agent and orchestration grants, and choose an optional integration type to see the matching setup command. This does not create or reveal credentials, sync or install software, or authorize panel run control. See [client setup](swarm-clients.md) and [Swarm control API](swarm-control-api.md).
- **Orchestrations:** Create or edit nodes and prerequisite edges. Save before starting a run; the launch form uses the saved definition. If start is uncertain, retry the identical request or check its run ID before starting again. Do not put secrets in inputs or rules.
- **Live runs:** See the execution tree with every dependency listed, selected versus actual model, pinned rule, admission timing, and recorded usage/cost. Change priority or reassign only queued nodes. Cancellation does not recall dispatched requests. DAG nodes use a single attempt with no automatic retry; a restart interrupts unfinished runs rather than replaying them. See [Panel DAG runs](swarm-runs.md).
- **Scheduler:** Set queue, concurrency, budget and provider limits. Changes take effect on router restart. The administrator sees aggregate live admission counters and cooldowns. These are not vendor subscription balances; missing costs are unreported, not zero.

## Isolated verification

With dashboard dependencies and a local Chromium executable already installed:

```sh
(cd dashboard && npm run build && npm run lint && npm test)
cargo build --locked --offline
ROUTEWISE_BROWSER=/path/to/chromium node --test tests/swarm_control.mjs tests/standalone_smoke.mjs
```

The browser test boots the real dashboard and Rust server against a disposable config, synthetic account, and loopback-only mock upstream. Without `ROUTEWISE_BROWSER` the browser test is skipped; the same command still runs the API tests. It does not use production accounts, credentials, or providers.
