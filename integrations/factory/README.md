# Factory worker (opt-in pilot)

This is an external Node 20+ worker, not a Routewise runtime dependency. It does not install a service, configure routing, start a public listener, grant credentials, merge, deploy, or send notifications. Keep the pilot disabled until the independent acceptance gates pass.

## Operator installation and allowlist

For dashboard registration, GitHub App connection setup, the admission preflight and external submission, see [Factory project onboarding](PROJECT-REGISTRY.md). The legacy operator-only worker registry remains supported.

Install `run-worker`, `worker.mjs`, `free-wire.mjs` and the executable `hooks/pre-push` into the root-owned, non-service-writable `/usr/local/libexec/routewise/factory/` (including all ancestors). Register the absolute `run-worker` path only in a supervisor lane that executes its fixed command as `routewise-worker`; do not run Routewise itself with the publisher's rights. If using a UID-transition launcher, authorize exactly one immutable no-arguments command and verify stdin/stdout and cancellation across that boundary. Preserve the existing `/usr/local/libexec/routewise/factory-podman-test` runner. Provision `/var/lib/routewise-worker/jobs` (`0700`, worker-owned, no symlink, disk quota) and the existing rootless systemd/Podman setup. Use one worker slot; do not share this UID with other services. `/usr/bin/gh` is required only for real PR publication; there is no fallback to `gh` desktop state, SSH agents, personal tokens or another model. For the free v2 pilot see [FREE-PILOT.md](FREE-PILOT.md) and [STAGING-RUNBOOK.md](STAGING-RUNBOOK.md); the JSON example below is v1 only.

Place this shape at `/etc/routewise/factory/projects.json` (root-owned, non-writable by worker, no symlinks). Values below are placeholders, not activatable defaults. The Routewise controller independently pins the same project, `revision`, maximum fix attempts, and `pr_url_prefix` (`https://github.com/OWNER/REPO/pull/`); its total deadline must cover editing, checks, cleanup and PR readback across all attempts. Rotate config, mirror and policy only while admission is stopped and jobs are drained.

```json
{
  "sample": {
    "repo": "OWNER/REPO",
    "base": "main",
    "revision": "<40-lowercase-hex-commit>",
    "mirror": "/var/lib/factory-mirrors/sample.git",
    "editable": ["src/greeting.rs"],
    "editor_image": "<64-lowercase-hex-local-image-ID>",
    "image": "<64-lowercase-hex-local-image-ID>",
    "model": "operator-approved-responses-model",
    "broker_socket": "/run/factory-inference/sample.sock",
    "checks": ["/usr/local/bin/build-and-test", "--offline"],
    "edit_seconds": 240,
    "test_seconds": 300,
    "max_fixes": 1,
    "retry_codes": [42]
  }
}
```

Use an operator-maintained local bare mirror, with the registered base ref pointing to the exact pinned commit and no mutable code/refs writable by the worker. This narrow pilot accepts ordinary regular Git blobs only, and edits existing files of unchanged non-executable mode in the explicit allowlist (no additions, deletion, renames, links or submodules). Do not allow build settings, tests, workflows, deploy scripts, dependency configuration or code that can influence a deployment. The image-owned command must build and test without relying on worker state; pre-stage dependencies. Reserve `retry_codes` for known application test failures from that command, never for setup, sandbox, timeout or auth failures. Untrusted code is only executed inside the isolated edit/build environments.

Bake `factory-codex-entry` at `/usr/local/bin/factory-codex-entry` in a reviewed local Linux image with pinned Codex CLI, `socat`, shell tools and working Codex `workspace-write` sandbox prerequisites. No privileged mode, nested-sandbox bypass, host auth mount or fallback is allowed if Codex cannot start. The worker runs with `--network=none`, read-only image, no capabilities, capped resources, explicit environment, and mounts only the job edit copy and a single approved Unix socket. Inside the container `socat` binds private loopback for Codex's Responses client. It is **not** an egress proxy. The operator must provision a separate credential-owning Unix-only broker restricted to the approved model and `POST /v1/responses`, with authenticated upstream, bounded requests/output/spend, no generic forwarding, and no request/response logging. Treat that socket as a scoped inference capability accessible from the editor container; validate its policy before enabling. No provider authentication is readable by the editor, written to jobs, or inherited by publishing. Project source and test diagnostics can be sent to the one approved inference provider; admit only non-secret work. The test container has no broker socket.

For the publisher, install an operator-approved GitHub App installation token scoped to only the repository or a dedicated fine-grained PAT with the needed Contents/PR permissions, at `/etc/routewise/factory/credentials/PROJECT` (regular file, root-owned, `0440` to the dedicated worker group, protected ancestors). Use a private disposable pilot repository and server-side rules that prevent this identity from changing the base or releasing/merging, and ensure creating a branch/draft PR cannot trigger deployment. Do not reuse or copy Mac `gh` auth. Only the separate publishing process reads this credential and passes it to fixed GitHub tools in a cleared environment. The checkout never gets that environment, never hosts the publishing hook and is never executed by the publisher.

## Protocol and recovery

The no-argument worker reads one JSON v1 request via stdin: `{version, job_id, project, revision, task, stage, attempt}`. The Rust job ID is 32 lowercase hex characters on the wire; the worker converts it deterministically to dashed UUID form for the Podman workspace, label and job branch. Use `work` or `publish`. Attempts begin at **1**, and `publish` must use the attempt that produced `ready`. Work emits only `{ "outcome": "ready" | "retryable_test_failure" | "failed" }`. Publication emits `not_published` or `publication_unknown` in the same shape; success is `{ "outcome": "published", "pr_url": "https://github.com/OWNER/REPO/pull/123", "commit_sha": "<40 lowercase hex>" }`. Raw prompts, model output and diagnostics are not sent to stdout/stderr. A bounded failed-test observation is private under the job directory and included as untrusted diagnostic data only in an authorized fix.

A trusted Git object store remains outside both mounts. The tester sees an exact materialization of a commit and can mutate only its disposable copy. The `ready` manifest binds job ID, registry, input, attempt, fixed checks/image, base, commit and tree; the publisher verifies commit ancestry and tree before using it. The only write is a normal create-only `refs/heads/factory/UUID` push and a draft PR from that branch. Publish intent is durable before any write. An ambiguous response triggers ref and PR readback, not a second push or PR creation. A prior matching open PR is a success only if both its head and remote branch equal the tested commit. An absent/conflicting readback after intent is `publication_unknown`, not a replay instruction.

The worker reconciles labeled containers on ordinary return; if cleanup cannot be confirmed it exits abnormally for controller quarantine. SIGKILL, host failure or a timeout at the controller boundary may interrupt cleanup. Stop admission, reconcile exact job-labeled containers and GitHub state privately, retain manifests/intent, then follow the controller's offline quarantine procedure. Do not clear the state as a method of retrying an ambiguous job. The worker does not garbage-collect the private scratch tree; enforce per-worker storage quota and an operator-owned retention rule.

## Local verification (no service or auth)

```sh
node --test integrations/factory/worker.test.mjs
sh -n integrations/factory/run-worker
sh -n integrations/factory/factory-codex-entry
sh -n integrations/factory/hooks/pre-push
```

The fixture uses real Git commits, a disposable bare repository and a stub PR channel; it does not verify the broker, GitHub permissions, live container isolation or notification. Before arming the pilot, check the exact installed build in a disposable Linux job: permitted Codex edit, clean container exit, failing committed tree → observed fix → passing committed tree, no host/provider secrets, cancellation cleanup, and a single exact-head PR on an explicitly authorized repository. Verify Hermes receipt separately via the notification owner.
