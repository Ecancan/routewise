#!/bin/sh
# Opt-in Debian worker host setup. Never called by the Routewise installer.
set -eu

worker=routewise-worker
worker_home=/var/lib/routewise-worker

usage() {
    printf 'Usage: %s --install | --smoke-test\n' "$0"
}

case "${1:-}" in
    --help|-h) usage; exit 0 ;;
    --install|--smoke-test) [ "$#" -eq 1 ] || { usage >&2; exit 2; } ;;
    *) usage >&2; exit 2 ;;
esac

fail() { printf '%s\n' "$*" >&2; exit 1; }
[ "$(id -u)" -eq 0 ] || fail 'Run this setup script as root.'
[ "$(stat -fc %T /sys/fs/cgroup)" = cgroup2fs ] || fail 'cgroup v2 is required.'

if [ "$1" = --install ]; then
    # shellcheck source=/dev/null
    . /etc/os-release
    [ "$ID" = debian ] || fail 'This installer supports Debian.'
    apt-get update
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        podman uidmap passt fuse-overlayfs dbus-user-session
    if ! getent passwd "$worker" >/dev/null; then
        useradd --create-home --home-dir "$worker_home" --shell /usr/sbin/nologin --user-group "$worker"
    fi
fi

entry=$(getent passwd "$worker") || fail 'Worker account missing.'
uid=$(id -u "$worker")
if [ "$uid" -eq 0 ] || [ "$(id -Gn "$worker")" != "$worker" ] || \
    [ "$(printf '%s\n' "$entry" | cut -d: -f6-7)" != "$worker_home:/usr/sbin/nologin" ]; then
    fail 'Refusing to use an unexpected worker account.'
fi
if [ -L "$worker_home" ] || [ "$(stat -c %u "$worker_home")" != "$uid" ]; then fail 'Unexpected worker home.'; fi
for kind in /etc/subuid /etc/subgid; do
    awk -F: -v u="$worker" '$1==u && $3>=65536 {ok=1} END {exit !ok}' "$kind" || \
        fail "No subordinate ID range in $kind for $worker."
done

if [ "$1" = --install ]; then
    chmod 0700 "$worker_home"
    loginctl enable-linger "$worker"
    systemctl start "user@$uid.service"
fi

runtime=/run/user/$uid
[ -S "$runtime/bus" ] || fail 'Worker systemd user bus is unavailable.'
as_worker() (
    cd "$worker_home"
    runuser -u "$worker" -- env -i HOME="$worker_home" USER="$worker" LOGNAME="$worker" \
        PATH=/usr/bin:/bin XDG_RUNTIME_DIR="$runtime" DBUS_SESSION_BUS_ADDRESS="unix:path=$runtime/bus" "$@"
)
rootless=$(as_worker podman info --format '{{.Host.Security.Rootless}} {{.Host.CgroupManager}}')
[ "$rootless" = 'true systemd' ] || fail "Unexpected Podman mode: $rootless"
printf '%s; %s\n' "$(as_worker podman --version)" "$rootless"
[ "$1" = --smoke-test ] || exit 0

image=docker.io/library/alpine:3.23
as_worker timeout 120 podman pull "$image" >/dev/null
image=$(as_worker podman image inspect --format '{{.Id}}' "$image")
# The test does not mount a host directory or share a host network/socket.
smoke() {
    name=$1
    shift
    as_worker timeout 60 podman run --pull=never --rm --name "$name" \
        --network=none --read-only --cap-drop=all --security-opt=no-new-privileges \
        --memory=128m --cpus=0.5 --pids-limit=64 "$image" /bin/sh -eu -c "$1"
}
name=rw-smoke-$(cat /proc/sys/kernel/random/uuid)
trap 'as_worker podman rm -f --ignore "$name" "$name-fail" >/dev/null 2>&1 || :' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
# Expansion belongs to the shell inside the test container.
# shellcheck disable=SC2016
smoke "$name" 'test "$(cat /sys/fs/cgroup/memory.max)" -eq 134217728; test "$(cat /sys/fs/cgroup/pids.max)" -eq 64; test -z "$(ip route)"; printf "PASS: resource limits and offline test\n"'
rc=0
smoke "$name-fail" 'exit 42' || rc=$?
[ "$rc" -eq 42 ] || fail "Expected test exit 42, got $rc."
for container in "$name" "$name-fail"; do
    rc=0
    as_worker podman container exists "$container" || rc=$?
    [ "$rc" -eq 1 ] || fail "Could not verify cleanup of $container (exit $rc)."
done
printf 'PASS: failing test exit status and cleanup on both paths (%s)\n' "$image"
