"""Opt-in gateway plugin. Requires the same HTTPS ROUTEWISE_STATUS_URL and
ROUTEWISE_REMOTE_API_KEY as the remote Routewise provider. Holding streaming
is profile-wide in Hermes; enable only on a dedicated gateway profile.
"""
import os
import secrets
import threading
import time
import urllib.parse
import urllib.request

_MARK = '[[routewise-png]]'
_LIMIT = 16 * 1024 * 1024
_pending = {}
_lock = threading.Lock()


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def prepare(request, session_id, turn_id, platform, provider, base_url, **kwargs):
    if platform != 'whatsapp' or not session_id or not turn_id:
        return
    key = (session_id, turn_id)
    origin = os.getenv('ROUTEWISE_STATUS_URL', '').rstrip('/')
    headers = dict(request.get('extra_headers') or {})
    with _lock:
        _pending.pop(key, None)
        if (provider != 'routewise' or not origin.startswith('https://')
                or (base_url or '').rstrip('/') != origin + '/v1'
                or not os.getenv('ROUTEWISE_REMOTE_API_KEY')
                or any(k.lower() in ('x-routewise-progress', 'x-routewise-images') for k in headers)):
            return
        session = next((v for k, v in headers.items() if k.lower() == 'x-routewise-session'), session_id)
        if not isinstance(session, str) or not (0 < len(session) <= 200 and session.isascii()
                                                and session.isprintable() and ' ' not in session):
            return
        nonce = secrets.token_hex(32)
        if len(_pending) >= 256:
            _pending.pop(next(iter(_pending)))
        _pending[key] = (time.monotonic(), origin, session, nonce)
    if not any(k.lower() == 'x-routewise-session' for k in headers):
        headers['X-Routewise-Session'] = session
    headers.update({'X-Routewise-Progress': nonce, 'X-Routewise-Images': 'png'})
    return {'request': dict(request, extra_headers=headers)}


def finish(response_text, session_id, turn_id, platform, **kwargs):
    if platform != 'whatsapp':
        return
    with _lock:
        scope = _pending.pop((session_id, turn_id), None)
    if not scope or not response_text.rstrip().endswith(_MARK):
        return
    started, origin, session, nonce = scope
    caption = response_text.replace(_MARK, '').strip()
    failed = caption + '\nImage unavailable.'
    if time.monotonic() - started > 3600 or origin != os.getenv('ROUTEWISE_STATUS_URL', '').rstrip('/'):
        return failed
    try:
        from gateway.platforms.base import cache_image_from_bytes
        url = origin + '/v1/worker/image?' + urllib.parse.urlencode({'session': session})
        req = urllib.request.Request(url, headers={
            'Authorization': 'Bearer ' + os.environ['ROUTEWISE_REMOTE_API_KEY'],
            'X-Routewise-Progress': nonce,
        })
        with urllib.request.build_opener(_NoRedirect()).open(req, timeout=10) as res:
            if res.status != 200 or res.headers.get_content_type() != 'image/png':
                return failed
            data = res.read(_LIMIT + 1)
        if len(data) > _LIMIT or not data.startswith(b'\x89PNG\r\n\x1a\n'):
            return failed
        path = cache_image_from_bytes(data, '.png')
        return (caption + '\nMEDIA:' + path).strip()
    except Exception:
        # Never log HTTP errors, headers or cache validation details.
        return failed


def register(ctx):
    ctx.register_hook('transform_llm_output', finish, hold_stream=True)
    ctx.register_middleware('llm_request', prepare)
