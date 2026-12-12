"""Read-only live event polling for Routewise sessions.

Talks to the Routewise management API (``GET /api/worker/live``) and yields
events as they arrive. Intended to be used alongside the routewise provider
plugin during streaming completions so Claude Code / Codex thinking steps,
tool calls, and agent messages surface in the client without re-executing
any tool.

Configuration (environment):
  ROUTEWISE_BASE_URL   Base URL of the Routewise server (default http://127.0.0.1:8766)
  ROUTEWISE_API_KEY    Bearer token for the management API (ROUTEWISE_REMOTE_API_KEY also accepted)
  ROUTEWISE_LIVE_POLL_INTERVAL  Seconds between polls (default 2)
  ROUTEWISE_LIVE_TIMEOUT        HTTP timeout in seconds (default 8)
  ROUTEWISE_LIVE_MAX_IDLE       Consecutive empty polls before stopping (default 15)

Usage::

    from integrations.hermes.routewise.live_events import poll_live_events

    for ev in poll_live_events(session_id, after=0):
        # ev is a dict with method/type/params/data fields
        display_live_event(ev)

The session id must match the X-Routewise-Session header sent with the
completion request (or the server-derived hash). Events are emitted by the
Routewise worker (var/live_<sid>.jsonl) during the run; this module only
reads them back, never re-executing any tool.
"""

from __future__ import annotations

import json
import os
import time
import urllib.error
import urllib.request
from typing import Iterator

BASE_URL = os.environ.get("ROUTEWISE_BASE_URL", "http://127.0.0.1:8766").rstrip("/")
API_KEY = os.environ.get("ROUTEWISE_API_KEY") or os.environ.get("ROUTEWISE_REMOTE_API_KEY", "")
POLL_INTERVAL = float(os.environ.get("ROUTEWISE_LIVE_POLL_INTERVAL", "2"))
TIMEOUT = float(os.environ.get("ROUTEWISE_LIVE_TIMEOUT", "8"))
MAX_IDLE = int(os.environ.get("ROUTEWISE_LIVE_MAX_IDLE", "15"))


def _headers() -> dict:
    h: dict[str, str] = {"Accept": "application/json"}
    if API_KEY:
        h["Authorization"] = f"Bearer {API_KEY}"
    return h


def fetch_live_events(session_id: str, after: int = 0) -> tuple[list[dict], bool, int]:
    """Fetch live events for a session.

    Returns ``(events, done, next_after)``.
    """
    url = f"{BASE_URL}/api/worker/live?session={session_id}&after={after}"
    req = urllib.request.Request(url, headers=_headers(), method="GET")
    try:
        with urllib.request.urlopen(req, timeout=TIMEOUT) as resp:
            data = json.loads(resp.read().decode("utf-8"))
    except (urllib.error.URLError, OSError, ValueError):
        return [], True, after
    if not isinstance(data, dict):
        return [], True, after
    events = data.get("events", [])
    if not isinstance(events, list):
        events = []
    done = bool(data.get("done", True))
    next_after = data.get("next_after", after + len(events))
    try:
        next_after = int(next_after)
    except (TypeError, ValueError):
        next_after = after + len(events)
    return events, done, next_after


def poll_live_events(
    session_id: str,
    after: int = 0,
    max_idle: int | None = None,
) -> Iterator[dict]:
    """Yield live events for a session until no more arrive.

    Polls every ``POLL_INTERVAL`` seconds. Stops after ``max_idle`` (default
    ``ROUTEWISE_LIVE_MAX_IDLE``, fallback 15) consecutive empty polls, or when
    the server reports ``done``.
    """
    limit = MAX_IDLE if max_idle is None else max_idle
    idle = 0
    while idle < limit:
        time.sleep(POLL_INTERVAL)
        events, done, next_after = fetch_live_events(session_id, after)
        for ev in events:
            yield ev
        if events:
            idle = 0
        else:
            idle += 1
        after = next_after
        if done:
            break
