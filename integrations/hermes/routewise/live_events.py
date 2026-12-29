"""Opt-in public progress for a single Routewise completion.

Create a new ProgressScope for every HTTP completion, pass scope.headers()
as extra headers, and consume poll_live_events(scope) concurrently. Use the
same server (ROUTEWISE_BASE_URL, without /v1) and same inference bearer
(ROUTEWISE_API_KEY or ROUTEWISE_REMOTE_API_KEY) for both requests.
"""

from __future__ import annotations

import json
import os
import secrets
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from typing import Iterator

BASE_URL = os.environ.get("ROUTEWISE_BASE_URL", "http://127.0.0.1:8766").rstrip("/")
API_KEY = os.environ.get("ROUTEWISE_API_KEY") or os.environ.get("ROUTEWISE_REMOTE_API_KEY", "")
POLL_INTERVAL = float(os.environ.get("ROUTEWISE_LIVE_POLL_INTERVAL", "2"))
TIMEOUT = float(os.environ.get("ROUTEWISE_LIVE_TIMEOUT", "8"))
MAX_IDLE = int(os.environ.get("ROUTEWISE_LIVE_MAX_IDLE", "15"))


@dataclass(frozen=True)
class ProgressScope:
    session_id: str
    _nonce: str = field(default_factory=lambda: secrets.token_hex(32), init=False, repr=False)

    def headers(self) -> dict[str, str]:
        return {"X-Routewise-Session": self.session_id, "X-Routewise-Progress": self._nonce}


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


_OPENER = urllib.request.build_opener(_NoRedirect())


def fetch_live_events(scope: ProgressScope, after: int = 0) -> tuple[list[dict], bool, int]:
    """Fetch (events, done, next_after) for the paired completion."""
    if not API_KEY or not isinstance(scope, ProgressScope):
        return [], True, after
    query = urllib.parse.urlencode({"session": scope.session_id, "after": after})
    req = urllib.request.Request(f"{BASE_URL}/v1/worker/live?{query}", headers={
        "Accept": "application/json", "Authorization": f"Bearer {API_KEY}",
        "X-Routewise-Progress": scope._nonce,
    })
    try:
        with _OPENER.open(req, timeout=TIMEOUT) as resp:
            data = json.load(resp)
    except urllib.error.HTTPError as error:
        error.close()
        # A poll can precede chat admission. The idle budget bounds retries.
        return [], error.code != 404, after
    except (urllib.error.URLError, OSError, ValueError):
        return [], True, after
    if not isinstance(data, dict) or not isinstance(data.get("events"), list):
        return [], True, after
    cursor = data.get("next_after")
    if type(cursor) is not int or cursor < after:
        return [], True, after
    return data["events"], data.get("done") is not False, cursor


def poll_live_events(
    scope: ProgressScope,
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
        events, done, after = fetch_live_events(scope, after)
        yield from events
        if done:
            break
        idle = 0 if events else idle + 1
        if idle < limit:
            time.sleep(POLL_INTERVAL)
