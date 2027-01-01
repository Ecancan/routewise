#!/bin/sh
# Trusted worker-side entrypoint. Arguments come from registered project policy,
# never the model or the incoming task. Runs only a child workspace of this job.
set -eu
export PATH=/usr/bin:/bin
fail() { printf 'factory-podman: %s\n' "$*" >&2; exit 125; }
[ "$#" -ge 4 ] || fail 'expected: JOB_UUID LOCAL_IMAGE_ID SECONDS EXECUTABLE [ARG ...]'
[ "$(id -un)" = routewise-worker ] || fail 'dedicated worker account required'
job=$1 image=${2#sha256:} seconds=$3
shift 3
printf '%s\n' "$job" | grep -qxE '[a-f0-9]{8}(-[a-f0-9]{4}){3}-[a-f0-9]{12}' || fail 'invalid job ID'
printf '%s\n' "$image" | grep -qxE '[a-f0-9]{64}' || fail 'expected a local image ID'
if ! printf '%s\n' "$seconds" | grep -qxE '[1-9][0-9]{0,3}' || [ "$seconds" -gt 1800 ]; then fail 'invalid deadline'; fi
case "$1" in /*) ;; *) fail 'expected an absolute container executable';; esac
workspace=/var/lib/routewise-worker/jobs/$job/tree
if [ ! -d "$workspace" ] || [ "$(realpath -e -- "$workspace")" != "$workspace" ]; then fail 'missing or redirected workspace'; fi
cd /
uid=$(id -u)
gid=$(id -g)
local_env() {
    env -i PATH=/usr/bin:/bin HOME=/var/lib/routewise-worker \
        XDG_RUNTIME_DIR="/run/user/$uid" DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/$uid/bus" "$@"
}
pod() { local_env podman --remote=false "$@"; }
[ "$(pod info --format '{{.Host.Security.Rootless}} {{.Host.CgroupManager}}')" = 'true systemd' ] || fail 'rootless systemd runtime required'
[ "$(pod image inspect --format '{{.Id}}' "$image")" = "$image" ] || fail 'approved image not present'
name=factory-${job}-$(cat /proc/sys/kernel/random/uuid)
cleanup() { pod rm -f --time 0 --ignore "$name" >/dev/null; }
trap 'cleanup || :' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
entrypoint=$1
shift
pod create --name "$name" --label "io.routewise.factory.job=$job" --pull=never \
    --network=none --read-only --image-volume=ignore --cap-drop=all --security-opt=no-new-privileges \
    --memory=2304m --cpus=2 --pids-limit=192 --log-driver=none \
    --userns=keep-id --user "$uid:$gid" --workdir /work --env HOME=/tmp \
    --tmpfs /tmp:rw,nosuid,nodev,size=256m --volume "$workspace:/work:rw,rprivate" \
    --entrypoint "$entrypoint" "$image" "$@" >/dev/null
# Wait on a child so TERM reaches this shell's trap even during a long test.
local_env timeout --foreground --kill-after=3s "$seconds" podman --remote=false start --sig-proxy=false --attach "$name" &
child=$!
trap 'kill "$child" 2>/dev/null || :; exit 130' INT
trap 'kill "$child" 2>/dev/null || :; exit 143' TERM
rc=0
wait "$child" || rc=$?
cleanup || fail 'could not remove test container'
trap - EXIT
exit "$rc"
