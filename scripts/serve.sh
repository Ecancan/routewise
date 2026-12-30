#!/bin/sh
# Run Routewise from this checkout: `scripts/serve.sh [routewise args]` (default: serve on 127.0.0.1:8766).
# Every supervisor (systemd, launchd) starts the server through this file. If bin/routewise is
# missing or older than the checkout it is rebuilt first, so `git pull` + a service restart is a
# complete upgrade. scripts/install.sh does the same build explicitly, with rollback and a health check.
set -eu
ROOT=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
BIN="$ROOT/bin/routewise"
# Supervisors start with a minimal PATH; rustup installs cargo under ~/.cargo/bin.
PATH="${CARGO_HOME:-${HOME:-}/.cargo}/bin:$PATH"
[ ! -d "$ROOT/bin/acp/bin" ] || PATH="$ROOT/bin/acp/bin:$PATH"
export PATH
# Pre-0.4 form `serve.sh -- --port N` still works.
if [ "${1:-}" = "--" ]; then shift; fi

if "$ROOT/scripts/install.sh" --needs-build; then
  if ! "$ROOT/scripts/install.sh" --build-only >&2; then
    [ -x "$BIN" ] || { echo "routewise: no binary at $BIN; run $ROOT/scripts/install.sh" >&2; exit 1; }
    echo "routewise: rebuild failed; starting the previous binary" >&2
  fi
fi
exec "$BIN" "$@"
