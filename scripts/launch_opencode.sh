#!/bin/sh
# Start OpenCode with the OpenRouter key Routewise already knows; never echo or copy it.
# Looks in the environment, then the env file next to the Routewise token
# ($HERMES_HOME/.env if that layout is in use, else ~/.config/routewise/env).
set -eu
if [ -z "${OPENROUTER_API_KEY:-}" ]; then
  if [ -n "${HERMES_HOME:-}" ] || [ -f "$HOME/.hermes/routewise-token" ]; then
    env_file="${HERMES_HOME:-$HOME/.hermes}/.env"
  else
    env_file="${XDG_CONFIG_HOME:-$HOME/.config}/routewise/env"
  fi
  if [ -f "$env_file" ]; then
    OPENROUTER_API_KEY=$(sed -n 's/^OPENROUTER_API_KEY=//p' "$env_file" | head -n 1 | sed "s/^[\"']//; s/[\"']\$//")
  fi
fi
[ -n "${OPENROUTER_API_KEY:-}" ] || { echo "OpenRouter key not found in environment or the Routewise env file" >&2; exit 1; }
export OPENROUTER_API_KEY
exec opencode "$@"
