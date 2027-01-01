# Factory v2 staging runbook (candidate only)

## Status and boundary

This is a protected, serial acceptance plan for the pinned candidate assembled from e71c6eff4a6105927b4d9b638f92035f89cecbbc plus the exact parent patch artifacts. It does not enable the feature, modify live configuration, publish/merge a PR, deploy, or notify Hermes. Controller/UI/provider fixtures are not live acceptance.

**Keep admission off.** The candidate worker accepts wire v2 only for the pinned free `edit`/`fix` path; leave Plan/Review empty. Keep v1 projects on their existing registry and launcher. Install the exact broker/editor/worker set together for the fixture; a legacy broker that lacks the receipt frame cannot attest a checkpoint. Activate no live route until independent QA and separate operator approval. The admission boundary is `src/api/factory.rs::reply` → authenticated owner resolution, loopback/same-origin policy, body/idempotency validation → `Factory::start`. Test that boundary separately from the worker fixture below.

## Executable offline rootless fixture

Use a disposable Linux host, never a shared or live worker. The script does not install or pull anything and stops if the fixture-only registry or exact installed worker/tester bytes differ. Before running:

1. Provision the dedicated `routewise-worker` account, private jobs directory and rootless systemd Podman per [README.md](README.md). Have Linux Node 26+ at `/usr/bin/node`; install the exact reviewed worker/tester files at their fixed paths in that document. No `/etc/routewise/factory/credentials` directory on this host. Keep controller admission off.
2. Use a local bare mirror with `main` pointing to a one-file seed: `greeting.txt`, mode `100644`, contents `base\n` (one LF). Use the exact base commit as `revision`. Protect the mirror and the registry from worker writes. Create the dedicated `/run/routewise-factory-free` directory owned by the fixture worker (`0700`); the socket must not exist.
3. Use the v1 project shape in [README.md](README.md) with one key, `factory-fixture`. Set `repo` to `fixture/sample`, `base` to `main`, `editable` to `["greeting.txt"]`, `free_target` to `pilot-free`, `model` to `recursive/flint-v1.1:free`, `broker_socket` to `/run/routewise-factory-free/inference.sock`, `retry_codes` to `[42]`, `max_fixes` to `1`, `edit_seconds` to `60` and `test_seconds` to `15`. Set `checks` to `["/usr/local/bin/factory-fixture-check"]`. The pinned local test image must contain the reviewed `factory-fixture-check` (mode 0755) at this path. Bake the pinned local editor from [FREE-PILOT.md](FREE-PILOT.md), with no test tools or credentials added. Set `editor_image` and `image` to their independently inspected, full local image IDs. Do not use floating tags or download in the fixture.
4. From the verified export, as `routewise-worker`, run `integrations/factory/staging-free-fixture.mjs`. Require its exit status 0 and its correlated JSON: red commit/42 → green descendant commit and exact tested tree/0, zero remaining job containers, `published:false`. The harness uses the installed launcher and real Podman, with synthetic upstream behind the real Unix broker. It passes no real credential and never sends publish. Retain the small job records for audit; a failed/aborted invocation must be reconciled by the exact printed or recorded job label before any repeat. Never operate on another job's containers.

## Current evidence (do not overstate)

- Four patch inputs were hash-verified and applied to a temporary index seeded from the exact pin: executor/free editor, Claude/Codex adapters, role policy, and t_29473622 Responses broker. The broker dependency is mandatory for provider-adapter acceptance.
- The free pilot enforces exactly one returned Chat Completions tool call and rejects multiple calls. It does **not** send `parallel_tool_calls:false`. Recursive/BF16's endpoint advertisement did not positively verify that parameter, so adding it with `require_parameters:true` is prohibited until a real endpoint capability response confirms support. Sequential-only handling is covered by fixture; multiple returned calls remain denied. The operator's parallel-call explanation is a hypothesis only, not cause evidence for either live failure.
- Candidate fixture run on Node v26.7.0: 70/70 Node tests passed after using a short TMPDIR for Unix sockets. Failed synthetic check `fa44c82d88a826ba6e2b512abda2c44daa065f56` exit 42 → distinct passing synthetic SHA `45286432e7909678514eba877c16cae73a87bde0` exit 0. Provider fixture completion SHA/tree are fixtures, not the staging repo.
- `cargo test --locked --test factory_lifecycle -- --test-threads=1`: 3/3 passed. A prior filtered command ran zero tests and is not counted as evidence.
- `npm test -- --run src/pages/orchestration/Orchestration.test.tsx`: 8/8 passed, using the existing dashboard dependency tree via symlink (no dependency copy).
- `python3 -m unittest discover -s integrations/hermes/tests -v`: 10 passed, 2 skipped (Hermes runtime and built Stage 1 binary integration). This does not prove a live Hermes notification.
- Existing executor tests demonstrate exact test commit, guarded PR publication, and merge readback fixtures; merge is a separate capability. None establishes the approved disposable repository's real branch protection, actual CI, credential scope, merge authorization or Hermes DM receipt.

Two prior real provider attempts against job IDs `e9ff138e-16c1-493d-b239-3a3ae600a71d` and `ef8d4a4d-789e-40ee-986b-65bd16b06bad` failed (first `invalid_completion`; second 85s editor budget with no usable provider metadata). Do not replay either. The positive control was a narrow one-tool request, `finish_reason=tool_calls`, index 0, cost 0, in 7s; this does not show why the editor loop failed. Before a newly authorized bounded trial, capture only redacted `finish_reason`, choice/index count, tool-call count/shape (not args), model/provider, cost fields, per-request elapsed time, loop step and sanitized error class. Keep single-call policy; discard partial editor state and do not relax path/hash/tool/model/cost checks.

## Preflight, all required before any live edit

1. Confirm the pinned source and candidate tree; compare actual staging job and worker installer SHA against the runbook's exact reviewed tree. Ensure only the one accountable Routewise service owner has the job slot. Record actual worker/service instance identifiers and tool versions. Never use a second executor or host fallback.
2. On the isolated staging worker, verify rootless Podman + systemd cgroups, approved local pinned editor/test images, dedicated worker UID, socket owner/group/mode, no network route from editor/tester, and no inherited secrets. Verify cleanup before/after with no job container/workspace left. Stop if any preflight differs; don't install or pull images automatically.
3. Use only the operator-approved private pilot repository, with Actions disabled and a pinned `main` revision containing a synthetic `greeting.js`. Confirm the repository and base read-only immediately before use. Pilot approval does not authorize broad personal auth, merge, deployment, arbitrary repositories, or paid fallback.
4. Publisher credential is not yet provisioned/verified: require a repository-scoped short-lived installation credential with only the minimum branch-content and PR permissions needed for the exact draft PR. No desktop `gh` state, personal PAT, org-wide permission or merge permission. Record credential source/permission evidence without copying the secret into the workspace or logs. Abort if branch protection/required checks cannot be verified.
5. OpenRouter key/account must be separately verified zero-spend, BYOK disabled and no paid fallback. Reconcile each broker receipt with provider-side zero-cost usage. Do not send `parallel_tool_calls:false` under `require_parameters` until endpoint support is positively advertised/tested. Bound every request, one trial only, with stop on timeout/quota/unknown result; no retries of ambiguous effects.
6. Hermes notification destination is not provisioned/verified. Require the approved dedicated test bot and one authorized private DM, verified allowlist, isolated Hermes profile/runtime and durable outbox. Do not use the user's normal bot or send to a guessed destination. Do not claim notification acceptance without reading back the single correlated DM receipt.
7. Confirm merge remains manual/off. A test-passing exact-SHA PR is not merge approval. Independent QA must accept the same tree and test SHA; no merge or deploy in this task.

## Serial acceptance sequence (never parallelize the single writer)

A. Record base SHA/tree, candidate tree, worker image IDs, broker ID, service/runner IDs, and clean job store. Confirm no prior unresolved intent. Use a fresh random job ID only after all gates above pass.

B. Submit one benign task limited to `greeting.js`. Verify model identity, provider identity, actual zero-price receipt and request ceiling before accepting each tool call. Require sequential one-call turns; reject multiple calls and malformed/parallel responses, retain no unverified changes. Do not log prompt/provider payload, headers, tool arguments, token or secret.

C. The trusted runner commits the edited candidate. Run the independent fixed test against that exact commit in a clean, isolated tester. Capture failing test SHA/status (if the expected test-driven correction path occurs). Only a known configured retryable test failure may create a fresh correction attempt from the trusted failed checkpoint. The new passed commit must descend from the failed SHA and pass the same trusted check. Verify no file/mode changes beyond the allowlist, then record exact passed SHA and tree. Never accept a model claim or an admission response as test evidence.

D. Stage `publish` separately, with the exact tested SHA. The publisher must verify repo, base, ref and PR readback; independently verify remote PR head equals test SHA and required CI status is for that exact SHA. If any readback is missing/mismatched, stop and reconcile; never replay uncertain publication. Record the PR URL/number and head SHA. Do not merge.

E. Independent QA reads the exact candidate/tree and actual PR head, verifies trusted CI and the staged result, and reports an independent accept/reject. Only the explicitly authorized owner may decide later merge. If separately authorized, normal branch protections and exact-SHA merge gates apply; manual merge remains default.

F. Once the exact PR/QA result is confirmed, initiate the Hermes flow from the approved DM with the same job correlation. Restart only the isolated gateway if restart recovery is part of this run. Read back exactly one DM notification containing the tested SHA and PR link, with no duplicate after restart; record message receipt and correlation. A local sink, poll, or fixture is not delivery evidence.

## Stop conditions / blockers

- Independent rootless execution of the combined candidate and a separately authorized live pilot are required; keep admission off until accepted.
- Prior real model attempts failed; a new run needs explicit isolated staging scope and a bounded diagnostic change, plus verified zero-price account. Parallel-call parameter support is unknown.
- Real rootless staging model edit/test must pass before PR.
- Scoped publisher credential and authorized Hermes bot/DM are still missing; the operator's repo approval alone does not grant those credentials or destination.
- Independent QA must accept the exact candidate/test SHA; merge and deploy remain out of scope without separate authorization.
