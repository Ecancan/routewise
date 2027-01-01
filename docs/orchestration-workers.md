# Software Factory worker host

The existing panel workflow runs text inference, not commands. This guide provisions a separate account for rootless test containers. It does not attach workers to Routewise or issue publish credentials.

## Debian host setup

On the worker host, as an administrator:

```sh
sudo sh scripts/install-worker-podman.sh --install
sudo sh scripts/install-worker-podman.sh --smoke-test
```

The opt-in installer checks cgroup v2 and creates `routewise-worker` with a private home and a persistent systemd user manager. No Docker daemon or Podman API socket is required. The smoke test pulls Alpine, then uses the local image ID for offline tests. It verifies memory/PID limits, exit-code propagation and container removal on success and failure. It does not remove cached images or prove that a project builds.

## Job execution contract

- Admit an authenticated background job for an explicitly registered project. Pin the base commit, job ID, project policy and completion target. Request text is data, never shell code or an image/volume override.
- Start with one active job. Run repository exploration, file changes, agent-issued project commands, builds and tests inside approved rootless Podman containers. Give the editor only the job's isolated workspace; the pilot allows edits to existing non-executable files listed in project policy. Never mount the live checkout, service or worker home, or a container engine socket. A missing or rejected container is a job failure, not permission to execute on the host.
- Pin approved images by digest and limit CPU, memory, PIDs, runtime and scratch storage. Only a scoped inference broker is available to the editor when configured; test containers are offline. Resolve dependencies separately if allowed by project policy. Do not expose GitHub credentials, provider credentials or other jobs to workloads. Construct Podman arguments in the trusted controller, not from a request or agent output.
- Let the controller record the validated edits as a commit, then test a fresh export of that exact tree in a separate container. Never publish files modified by an independent test run. If tests fail, pass bounded diagnostics back to a containerized editor; after any new edit rerun checks on the new commit. Remove owned containers on success, failure or cancellation; reconcile labeled leftovers after restart rather than using global pruning.
- Once local checks pass, a separate credentialed publisher may open a PR for the tested commit. Only the policy-controlled merge service may merge when automatic merge is enabled and required GitHub checks and protections permit the exact PR head; the coding and test agents cannot publish or merge. Reconcile ambiguous writes by reading the exact repository, PR and revision. Report the verified PR, test and merge outcome to Hermes. A merge does not deploy.

## Worker-side test entrypoint

Run `sh scripts/factory-podman-test.sh JOB_UUID LOCAL_IMAGE_ID SECONDS /absolute/test-command arg...` as `routewise-worker`. The trusted job controller supplies all arguments from the registered project policy and prepares `/var/lib/routewise-worker/jobs/JOB_UUID/tree`. A local image ID identifies an already reviewed image; the runner never pulls it. Mount only that job's tree, not its Git credentials or the publisher's checkout. Prestage dependencies per project; tests do not have network access. Send TERM to the runner on cancellation and do not publish unless the expected checks returned zero and the candidate identity still matches. The runner passes through the command's exit status; a timeout returns nonzero. On hard shutdown the controller must reconcile labeled leftovers before reusing a workspace. This script enforces container resource ceilings but does not enforce an aggregate workspace disk quota; admission and disk quotas belong to the trusted deployment policy.

## Capacity targets

Start a single-worker pilot on the existing 4 vCPU / 4 GiB host only after testing resource admission, and serialize cargo, frontend builds and browser checks. Do not assume a small smoke test sizes a real build. An initial target for one full Routewise Rust/Node job alongside the control plane is 4 vCPU, 8 GiB RAM and 80 GiB disk. These are planning values, not measured minimums. Check Proxmox node headroom first, then measure container peak memory, OOM events, wall time and peak storage during a clean build and a warm build before raising concurrency. No GPU is needed for the container tests or when inference runs through remote providers.
