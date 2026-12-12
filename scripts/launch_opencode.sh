#!/bin/sh
# Start OpenCode with the existing Hermes OpenRouter key; never echo or copy it.
set -eu
if [ -z "${OPENROUTER_API_KEY:-}" ]; then
  env_file="${HERMES_HOME:-$HOME/.hermes}/.env"
  if [ -f "$env_file" ]; then
    OPENROUTER_API_KEY=$(sed -n 's/^OPENROUTER_API_KEY=//p' "$env_file" | head -n 1 | sed "s/^[\"']//; s/[\"']\$//")
  fi
fi
[ -n "${OPENROUTER_API_KEY:-}" ] || { echo "OpenRouter key not found in environment or Hermes .env" >&2; exit 1; }
export OPENROUTER_API_KEY
exec opencode "$@"
