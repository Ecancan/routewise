#!/bin/sh
# Run on Linux as the dedicated routewise-worker user after --smoke-test.
set -eu
runner=${1:?path to factory-podman-test.sh}
image=${2:?local Alpine image ID}
job=$(cat /proc/sys/kernel/random/uuid)
root=/var/lib/routewise-worker/jobs
mkdir -p "$root"
mkdir "$root/$job"
mkdir "$root/$job/tree"
trap 'rm -rf -- "$root/$job"' EXIT

printf 'fixture\n' > "$root/$job/tree/test-data"
run() { sh "$runner" "$job" "$image" "$@"; }
run 10 /bin/sh -eu -c '
  test "$(cat test-data)" = fixture
  test -z "$(ip route)"
  test ! -S /run/podman/podman.sock
  test -z "${FACTORY_TEST_HOST_SECRET:-}"
  test "$(cat /sys/fs/cgroup/memory.max)" -eq 2415919104
  test "$(cat /sys/fs/cgroup/pids.max)" -eq 192
  touch /work/proof
'
test -f "$root/$job/tree/proof"
rc=0
run 10 /bin/sh -c 'exit 42' || rc=$?
test "$rc" -eq 42
rc=0
run 1 /bin/sh -c 'sleep 15' || rc=$?
test "$rc" -eq 124

sh "$runner" "$job" "$image" 30 /bin/sh -c 'touch /work/started; sleep 30' &
active=$!
for i in 1 2 3 4 5 6 7 8 9 10; do
    [ ! -e "$root/$job/tree/started" ] || break
    sleep 1
done
kill -TERM "$active"
rc=0
wait "$active" || rc=$?
test -f "$root/$job/tree/started"
test "$rc" -eq 143

rc=0
sh "$runner" '../etc' "$image" 10 /bin/true || rc=$?
test "$rc" -eq 125
left=$(podman ps -a -q --filter "label=io.routewise.factory.job=$job")
test -z "$left"
printf '%s\n' 'PASS: real workspace test, isolation, failing exit, deadline and cleanup'
