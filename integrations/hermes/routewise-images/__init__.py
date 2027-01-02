"""Opt-in WhatsApp delivery for native Codex PNGs from a remote Routewise."""
import hashlib
import os
import secrets
import threading
import urllib.parse
import urllib.request
from collections import OrderedDict

_pending = OrderedDict()
_lock = threading.Lock()
_MARK = '[routewise:png]'
_LIMIT = 10 * 1024 * 1024


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def prepare(request, *, session_id, turn_id, platform, provider, base_url, **kwargs):
    if platform != 'whatsapp' or provider != 'routewise' or not session_id or not turn_id:
        return None
    origin = os.getenv('ROUTEWISE_STATUS_URL', '').rstrip('/')
    if not origin.startswith('https://') or str(base_url).rstrip('/') != origin + '/v1':
        return None
    if not os.getenv('ROUTEWISE_REMOTE_API_KEY'):
        return None
    headers = dict(request.get('extra_headers') or {})
    lower = {k.lower(): v for k, v in headers.items()}
    if 'x-routewise-progress' in lower:
        return None
    session = lower.get('x-routewise-session')
    if not session:
        session = hashlib.sha256(session_id.encode()).hexdigest()
        headers['X-Routewise-Session'] = session
    nonce = secrets.token_hex(32)
    headers.update({'X-Routewise-Progress': nonce, 'X-Routewise-Images': 'png'})
    with _lock:
        key = (session_id, turn_id)
        _pending[key] = origin, session, nonce
        _pending.move_to_end(key)
        if len(_pending) > 256:
            _pending.popitem(last=False)
    return {'request': {**request, 'extra_headers': headers}}


def deliver(response_text, *, session_id, turn_id, platform, **kwargs):
    if platform != 'whatsapp':
        return None
    with _lock:
        scope = _pending.pop((session_id, turn_id), None)
    if not scope or not response_text.rstrip().endswith(_MARK):
        return None
    origin, session, nonce = scope
    url = origin + '/v1/worker/live?' + urllib.parse.urlencode({'session': session})
    try:
        from gateway.platforms.base import cache_image_from_bytes
        req = urllib.request.Request(url, headers={
            'Authorization': 'Bearer ' + os.environ['ROUTEWISE_REMOTE_API_KEY'],
            'X-Routewise-Progress': nonce, 'Accept': 'image/png'})
        with urllib.request.build_opener(_NoRedirect()).open(req, timeout=15) as resp:
            if resp.status != 200 or resp.headers.get_content_type() != 'image/png':
                raise ValueError('Unexpected response')
            data = resp.read(_LIMIT + 1)
        if len(data) > _LIMIT or not data.startswith(b'\x89PNG\r\n\x1a\n'):
            raise ValueError('Invalid PNG')
        path = cache_image_from_bytes(data, '.png')
    except (OSError, KeyError, ValueError, ImportError):
        return 'Generated image could not be downloaded.'
    caption = response_text.rstrip().removesuffix(_MARK).strip()
    return f'{caption}\nMEDIA:{path}'.strip()


def register(ctx):
    ctx.register_middleware('llm_request', prepare)
    ctx.register_hook('transform_llm_output', deliver)
