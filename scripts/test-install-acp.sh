#!/bin/sh
# Networked installer acceptance test; never restart an installed service.
set -eu
cd "$(dirname "$0")/.."
scripts/install.sh --help | grep -q -- --with-acp
mkdir -p target
testdir=$(mktemp -d "$PWD/target/acp-test.XXXXXXXX")
trap 'rm -rf "$testdir"' EXIT
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export HOME="$testdir" HERMES_HOME="$testdir/hermes" ROUTEWISE_VAR_DIR="$testdir/var"
scripts/install.sh --no-rustup --no-restart --with-acp
# Exercise the supervisor path with a minimal PATH and no provider login.
python3 - <<'PY'
import json, os, select, subprocess

for adapter in ("codex-acp", "claude-agent-acp"):
    env = {"PATH": "/usr/bin:/bin", "HOME": os.environ["HOME"]}
    with subprocess.Popen(["bin/acp/bin/" + adapter], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, env=env, text=True) as proc:
        try:
            request = {"jsonrpc": "2.0", "id": 1, "method": "initialize",
                       "params": {"protocolVersion": 1, "clientCapabilities": {}}}
            print(json.dumps(request), file=proc.stdin, flush=True)
            assert select.select([proc.stdout], [], [], 20)[0], adapter + " timed out"
            response = json.loads(proc.stdout.readline())
            assert response["id"] == 1 and response["result"]["protocolVersion"] == 1
            print(adapter + ": ACP v1")
        finally:
            proc.kill()
PY
test ! -e "$ROUTEWISE_VAR_DIR/routes.json"
