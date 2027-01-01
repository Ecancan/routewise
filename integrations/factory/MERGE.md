# Factory merge gate (off by default)

The existing work and publisher stages are unchanged. The publisher pushes only
its tested job ref and opens a **draft**; neither it nor an agent can merge.
`manual` is the default per registered project. To opt in, a ready panel admin
saves `merge_mode: "after_tests"`, nonempty `required_checks`, and its current
integer `revision` (starting at 0) through `PUT /api/factory/policies/{project}`.
The request requires an exact same-origin `Origin` and a panel session cookie.
`GET /api/factory/policies` lists registered projects with their current values.
Stale revisions return 409. Each successful change records actor, time, previous
and new values in the private SQLite `factory_policy_audit` table atomically.

An operator must separately add this optional block to the registered project
in `ROUTEWISE_FACTORY_PROJECTS` and install the pinned adapter outside the job
workspace, without mounting it or its credentials into editor/tests/publisher:

```json
{"merge":{"adapter":"/usr/local/libexec/routewise/factory/run-merge-adapter","base":"main","credential_file":"/etc/routewise/factory/sample-merge.json","check_apps":{"trusted-ci":12345},"wait_seconds":900}}
```

`run-merge-adapter` needs a supported Node runtime at its pinned `/usr/bin/node`
path, with `merge-adapter.mjs` and `merge-policy.mjs` in its trusted installation.
Pin the exact registered GitHub repository via `pr_url_prefix`, the actual base
SHA via `revision`, and the same base name/repository in the publisher config.
The private credential file accepts `read_token` and `write_token`; provision
and rotate it atomically at mode 0600, readable by the Routewise service only.
Use repository-scoped read permissions for PRs, checks and branch protection
(including Administration: read for protection readback). Use a different,
single-repository GitHub App installation credential for writes with only Pull
requests: write (ready) and Contents: write (merge). Never grant it branch or
ruleset bypass, Administration: write, approval rights by policy, or use the
publisher's credential. No secret is passed on argv or printed. The adapter
uses GitHub.com only, with no redirect/retry or configurable API origin.

The pilot requires classic branch protection with admin enforcement, no force
pushes/deletion or review bypass, required approvals, strict required checks and
pinned producer app IDs for selected checks. Keep all applicable rulesets and
GitHub review gates enabled. The selected check producer must be independently
trusted to attest to the exact commit; do not register an identity that a job's
editable workflow can spoof. Rulesets alone, ambiguous or incomplete check
inventories, pending approval/checks, altered PR identity, and GitHub queue
requirements cannot be relaxed by this adapter. Verify permissions and rules
with a disposable registered project before any rollout.

The scheduler alone supplies the tested head, PR number, expected ref/base and
checks. The opt-in must be present at admission and the exact policy revision
must still be current at each write. Any intervening save invalidates pending
jobs, including disable then re-enable. A separately claimed ready transition
checks provider protection and identity first; a fresh inspection must see
non-draft before the original draft guard can pass. The merge API receives the
exact tested head SHA and relies on GitHub to re-enforce current protections at
the write. GitHub does not expose a simultaneous expected-base SHA argument;
strict up-to-date checks and prevention of force-pushes are prerequisites.
A policy save cannot acknowledge disable ahead of a local in-flight write
claim; a provider request dispatched before disable may settle afterward.

A persistent single-slot `merge_pending` gate polls only until its deadline.
A crash after either write claim never replays that write: the ready phase is
observed with GET; a claimed merge only performs readback. A `succeeded` job
means a PR was published, not merged. `pr_url` and `commit_sha` remain available
when blocked. Only `merge_status: "merged"` with the provider-read `merge_sha`
confirms that the exact PR was merged. `unknown` means a claim could not be
reconciled; inspect the PR manually, never replay the write. `merge_reason`
reports the current hold or terminal reason without underlying credentials.
