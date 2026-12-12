#!/bin/bash
# macOS: install/refresh the Routewise LaunchAgent. Run in your own terminal (Hermes blocks
# launchctl from inside its gateway). Expects the project at ~/routewise, built with scripts/install.sh.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
PLIST=$HOME/Library/LaunchAgents/com.local.routewise.plist
mkdir -p "$HOME/Library/LaunchAgents" "$HOME/.hermes/logs"
sed "s#__HOME__#$HOME#g" "$HERE/com.local.routewise.plist.template" > "$PLIST"
plutil -lint "$PLIST" || exit 1
launchctl bootout "gui/$(id -u)/com.local.routewise" 2>/dev/null
# A manually started server (Rust, or a pre-0.4 Python one) would hold the port.
for pid in $(lsof -nP -t -iTCP:8766 -sTCP:LISTEN -a -c routewise 2>/dev/null) $(lsof -nP -t -iTCP:8766 -sTCP:LISTEN -a -c python3 2>/dev/null); do kill "$pid"; done
sleep 2
launchctl bootstrap "gui/$(id -u)" "$PLIST" && echo "LaunchAgent yüklendi"
sleep 6
echo "health: $(curl -s http://127.0.0.1:8766/health)"
launchctl print "gui/$(id -u)/com.local.routewise" 2>/dev/null | grep -E "^\s*(state|pid) =" | head -2
