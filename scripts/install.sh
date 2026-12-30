#!/bin/sh
# Routewise installer, upgrader and Python -> Rust migration tool. Safe to re-run.
#
#   scripts/install.sh              build bin/routewise, migrate pre-0.4 leftovers, restart the
#                                   service if one is installed, health-check, roll back on failure
#   scripts/install.sh --pull       git pull --ff-only first (the one-command upgrade)
#
# Options:
#   --with-acp       install pinned Codex and Claude ACP adapters (requires npm)
#   --pull           update the checkout with `git pull --ff-only` before building
#   --no-restart     build and migrate only; leave a running service alone
#   --no-rustup      never install the Rust toolchain; fail if cargo is missing
#   --service NAME   systemd unit / launchd label to restart (default: routewise / com.local.routewise)
#   --port N         port for the post-restart health check (default: 8766)
# Internal (used by scripts/serve.sh): --needs-build, --build-only
set -eu

ROOT=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
BIN_DIR="$ROOT/bin"
BIN="$BIN_DIR/routewise"
STAMP="$BIN_DIR/.build-rev"
MIN_RUST="1.80"
PATH="${CARGO_HOME:-${HOME:-}/.cargo}/bin:$PATH"
export PATH

ACP=0 PULL=0 RESTART=1 RUSTUP=1 SERVICE="" PORT=8766 MODE=full
while [ $# -gt 0 ]; do
  case "$1" in
    --with-acp) ACP=1 ;;
    --pull) PULL=1 ;;
    --no-restart) RESTART=0 ;;
    --no-rustup) RUSTUP=0 ;;
    --service) SERVICE=${2:?--service needs a name}; shift ;;
    --port) PORT=${2:?--port needs a number}; shift ;;
    --needs-build) MODE=needs-build ;;
    --build-only) MODE=build-only ;;
    -h|--help) sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "install.sh: unknown option: $1 (see --help)" >&2; exit 2 ;;
  esac
  shift
done

say() { printf '==> %s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*" >&2; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

# The checkout revision the binary must match; empty outside a git checkout.
source_rev() { git -C "$ROOT" rev-parse HEAD 2>/dev/null || true; }

needs_build() {
  [ -x "$BIN" ] || return 0
  rev=$(source_rev)
  [ -n "$rev" ] && [ "$(cat "$STAMP" 2>/dev/null || true)" != "$rev" ]
}

version_ge() { # version_ge 1.83.0 1.80 -> true when $1 >= $2
  [ "$(printf '%s\n%s\n' "$2" "$1" | sort -t. -k1,1n -k2,2n -k3,3n | head -n 1)" = "$2" ]
}

ensure_toolchain() {
  if ! command -v cc >/dev/null 2>&1 && ! command -v gcc >/dev/null 2>&1 && ! command -v clang >/dev/null 2>&1; then
    case "$(uname -s)" in
      Darwin) die "no C compiler (needed for the bundled SQLite). Run: xcode-select --install" ;;
      *) die "no C compiler (needed for the bundled SQLite). Debian/Ubuntu: sudo apt install build-essential; Fedora: sudo dnf install gcc" ;;
    esac
  fi
  if ! command -v cargo >/dev/null 2>&1; then
    [ "$RUSTUP" = 1 ] || die "cargo not found; install Rust from https://rustup.rs (or re-run without --no-rustup)"
    command -v curl >/dev/null 2>&1 || die "cargo not found and curl is missing; install Rust from https://rustup.rs"
    say "Installing the Rust toolchain with rustup (minimal profile, into ~/.cargo and ~/.rustup)"
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --no-modify-path
    command -v cargo >/dev/null 2>&1 || die "rustup finished but cargo is still not on PATH"
  fi
  have=$(rustc --version 2>/dev/null | awk '{print $2}')
  if [ -z "$have" ]; then
    # rustup without a default toolchain (fresh rustup, or a different RUSTUP_HOME).
    command -v rustup >/dev/null 2>&1 || die "rustc does not run; reinstall Rust from https://rustup.rs"
    say "Selecting the stable Rust toolchain"
    rustup default stable
    have=$(rustc --version | awk '{print $2}')
  fi
  if ! version_ge "$have" "$MIN_RUST"; then
    command -v rustup >/dev/null 2>&1 || die "Rust $have is older than $MIN_RUST; update your toolchain"
    say "Updating Rust $have to the current stable toolchain"
    rustup update stable
  fi
}

build() {
  ensure_toolchain
  say "Building routewise (cargo build --release --locked)"
  (cd "$ROOT" && cargo build --release --locked)
  mkdir -p "$BIN_DIR"
  if [ -x "$BIN" ]; then cp -p "$BIN" "$BIN.prev"; fi
  # Copy then rename: replacing a running executable in place fails with "text file busy".
  cp "$ROOT/target/release/routewise" "$BIN.tmp"
  chmod 755 "$BIN.tmp"
  mv -f "$BIN.tmp" "$BIN"
  source_rev > "$STAMP"
  say "Installed $("$BIN" version) at $BIN"
}

# Pre-0.4 installs ran Python from this checkout. Keep their state, drop their runtime.
migrate_legacy() {
  legacy="$ROOT/src/routewise"
  if [ -d "$legacy" ]; then
    for f in routes.json capability_matrix.json capability_matrix.md dashboard-host.json; do
      [ -f "$legacy/$f" ] || continue
      if [ -e "$ROOT/var/$f" ]; then
        warn "kept $legacy/$f: var/$f already exists (compare them, then delete the old one)"
      else
        mkdir -p "$ROOT/var"
        mv "$legacy/$f" "$ROOT/var/$f"
        say "Moved $f from src/routewise/ to var/"
      fi
    done
    if [ -z "$(find "$legacy" -type f ! -name '*.pyc' 2>/dev/null)" ]; then
      rm -rf "$legacy"
      say "Removed the old Python package directory src/routewise/"
    fi
  fi
  if [ -f "$ROOT/.venv/pyvenv.cfg" ]; then
    rm -rf "$ROOT/.venv"
    say "Removed the old Python virtualenv .venv/"
  fi
  for d in "$ROOT"/src/*.egg-info "$ROOT/.pytest_cache"; do
    if [ -e "$d" ]; then rm -rf "$d"; fi
  done
  # The 0.3 transition built the Rust port under rust/; that directory is no longer tracked.
  if [ -d "$ROOT/rust" ] && [ -z "$(git -C "$ROOT" ls-files rust 2>/dev/null)" ]; then
    rm -rf "$ROOT/rust"
    say "Removed the old rust/ build directory"
  fi
  link_cli
  fix_systemd_dropins
}

# `routewise` on PATH: replace a pip-generated launcher (or our old link) with the binary.
link_cli() {
  [ -n "${HOME:-}" ] || return 0
  target="$HOME/.local/bin/routewise"
  if [ -L "$target" ] || [ ! -e "$target" ]; then
    mkdir -p "$HOME/.local/bin"
    ln -sfn "$BIN" "$target"
  elif head -n 1 "$target" 2>/dev/null | grep -q python; then
    mv "$target" "$target.python-bak"
    ln -s "$BIN" "$target"
    say "Replaced the old Python launcher $target (backup: $target.python-bak)"
  else
    warn "$target exists and is not ours; left it alone"
    return 0
  fi
  case ":$PATH:" in *":$HOME/.local/bin:"*) ;; *) warn "add ~/.local/bin to PATH to run 'routewise' directly" ;; esac
}

as_root() { if [ "$(id -u)" = 0 ]; then "$@"; else sudo "$@"; fi; }

# The 0.3 transition pointed systemd straight at rust/target/... with a drop-in; serve.sh owns that now.
fix_systemd_dropins() {
  command -v systemctl >/dev/null 2>&1 || return 0
  name=${SERVICE:-routewise}
  for d in "/etc/systemd/system/$name.service.d" "${XDG_CONFIG_HOME:-${HOME:-}/.config}/systemd/user/$name.service.d"; do
    [ -d "$d" ] || continue
    for f in "$d"/*.conf; do
      if [ ! -f "$f" ] || ! grep -q 'rust/target/release/routewise' "$f"; then continue; fi
      case "$d" in
        /etc/*) as_root rm -f "$f" && as_root systemctl daemon-reload ;;
        *) rm -f "$f" && systemctl --user daemon-reload ;;
      esac
      say "Removed the transition drop-in $f (the unit runs scripts/serve.sh again)"
    done
  done
}

health() {
  i=0
  while [ $i -lt 45 ]; do
    curl -fsS -m 2 "http://127.0.0.1:$PORT/health" >/dev/null 2>&1 && return 0
    sleep 2; i=$((i + 1))
  done
  return 1
}

# Echoes how the service was restarted, or nothing when no service is installed.
restart_service() {
  if command -v systemctl >/dev/null 2>&1; then
    unit="${SERVICE:-routewise}.service"
    if systemctl cat "$unit" >/dev/null 2>&1; then
      exec_line=$(systemctl show -p ExecStart --value "$unit" 2>/dev/null || true)
      case "$exec_line" in *serve.sh*|*bin/routewise*) ;; *) warn "$unit does not start scripts/serve.sh; set ExecStart=/bin/sh $ROOT/scripts/serve.sh" ;; esac
      as_root systemctl restart "$unit" && echo "systemctl restart $unit" && return 0
    elif systemctl --user cat "$unit" >/dev/null 2>&1; then
      systemctl --user restart "$unit" && echo "systemctl --user restart $unit" && return 0
    fi
  fi
  if [ "$(uname -s)" = Darwin ]; then
    label=${SERVICE:-com.local.routewise}
    if launchctl print "gui/$(id -u)/$label" >/dev/null 2>&1; then
      launchctl kickstart -k "gui/$(id -u)/$label" && echo "launchctl kickstart $label" && return 0
    fi
  fi
  return 0
}

case "$MODE" in
  needs-build) needs_build; exit $? ;;
  build-only) build; exit 0 ;;
esac

if [ "$PULL" = 1 ]; then
  say "Updating the checkout (git pull --ff-only)"
  git -C "$ROOT" pull --ff-only
fi
if [ "$ACP" = 1 ]; then
  command -v npm >/dev/null || die "--with-acp requires npm"
  mkdir -p "$BIN_DIR/acp"
  npm install --prefix "$BIN_DIR/acp" --no-audit --no-fund --save-exact \
    node@22.24.0 @agentclientprotocol/codex-acp@2.18.0 @agentclientprotocol/claude-agent-acp@0.120.1
  mkdir -p "$BIN_DIR/acp/bin"
  for adapter in codex-acp claude-agent-acp; do
    test -x "$BIN_DIR/acp/node_modules/.bin/$adapter" || die "missing $adapter"
    wrapper=$(mktemp "$BIN_DIR/acp/bin/.wrapper.XXXXXX")
    cat > "$wrapper" <<'WRAPPER'
#!/bin/sh
dir=$(CDPATH='' cd -- "$(dirname -- "$0")/../node_modules/.bin" && pwd) || exit 1
export PATH="$dir:$PATH"
exec "$dir/${0##*/}" "$@"
WRAPPER
    chmod 755 "$wrapper"
    mv -f "$wrapper" "$BIN_DIR/acp/bin/$adapter"
  done
fi
old_version=$([ -x "$BIN" ] && "$BIN" version 2>/dev/null || echo "none (Python or fresh install)")
build
migrate_legacy
if [ "$RESTART" = 0 ]; then
  say "Done. Start it with: $ROOT/scripts/serve.sh"
  exit 0
fi
how=$(restart_service)
if [ -z "$how" ]; then
  say "No routewise service installed. Start it with: $ROOT/scripts/serve.sh (supervisor files: deploy/)"
  exit 0
fi
say "Restarted ($how); waiting for http://127.0.0.1:$PORT/health"
if health; then
  say "Healthy. $old_version -> $("$BIN" version)"
  exit 0
fi
warn "the new binary did not become healthy"
if [ -x "$BIN.prev" ]; then
  mv -f "$BIN.prev" "$BIN"
  source_rev > "$STAMP" # pin the rollback so serve.sh does not rebuild the failing version on restart
  restart_service >/dev/null
  health && die "rolled back to $("$BIN" version); check the service log, then re-run scripts/install.sh"
fi
die "service is not healthy; check its log. To go back to the last Python release: git checkout v0.3.0 (see docs/upgrading.md)"
