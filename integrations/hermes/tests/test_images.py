import hashlib
import importlib.util
import os
from pathlib import Path
import sys
import unittest
from unittest.mock import MagicMock, patch

spec = importlib.util.spec_from_file_location('images', Path(__file__).parents[1] / 'routewise-images/__init__.py')
assert spec and spec.loader
images = importlib.util.module_from_spec(spec)
spec.loader.exec_module(images)
ORIGIN = 'https://router.invalid'


class Images(unittest.TestCase):
    def setUp(self):
        images._pending.clear()
        env = patch.dict(os.environ, ROUTEWISE_STATUS_URL=ORIGIN, ROUTEWISE_REMOTE_API_KEY='fixture')
        env.start()
        self.addCleanup(env.stop)
        self.ctx = dict(platform='whatsapp', session_id='s', turn_id='turn')
        self.request = dict(extra_headers={'X-Test': 'keep'})
        self.args = dict(self.ctx, provider='routewise', base_url=ORIGIN+'/v1', request=self.request)
        opener = patch('urllib.request.build_opener')
        self.open = opener.start().return_value.open
        self.addCleanup(opener.stop)
        self.res = self.open.return_value.__enter__.return_value
        self.res.status = 200
        self.res.headers.get_content_type.return_value = 'image/png'
        self.res.read.return_value = b'\x89PNG\r\n\x1a\nfixture'
        self.cache = MagicMock(return_value='/cache/local.png')
        modules = patch.dict(sys.modules, {'gateway.platforms.base': MagicMock(cache_image_from_bytes=self.cache)})
        modules.start()
        self.addCleanup(modules.stop)

    def test_registration_and_scope(self):
        ctx = MagicMock()
        images.register(ctx)
        ctx.register_hook.assert_called_once_with('transform_llm_output', images.deliver)
        ctx.register_middleware.assert_called_once_with('llm_request', images.prepare)
        for change in [dict(provider='other'), dict(platform='cli'), dict(turn_id=''),
                       dict(base_url=ORIGIN+'.evil/v1'), dict(session_id=''),
                       dict(request={'extra_headers': {'x-routewise-progress': 'existing'}})]:
            self.assertIsNone(images.prepare(**{**self.args, **change}))
        self.assertFalse(images._pending)

    def test_text_does_not_fetch_or_replay(self):
        images.prepare(**self.args)
        self.assertIsNone(images.deliver('hello', **self.ctx))
        self.assertIsNone(images.deliver(images._MARK, **self.ctx))
        self.open.assert_not_called()

    def test_only_latest_request_of_matching_turn_can_fetch_once(self):
        def headers():
            return images.prepare(**self.args)['request']['extra_headers']
        first, latest = headers(), headers()
        self.assertNotEqual(first['X-Routewise-Progress'], latest['X-Routewise-Progress'])
        self.assertEqual(latest['X-Test'], 'keep')
        self.assertNotIn('X-Routewise-Progress', self.request['extra_headers'])
        for change in [dict(turn_id='other'), dict(session_id='other'), dict(platform='cli')]:
            self.assertIsNone(images.deliver(images._MARK, **{**self.ctx, **change}))
        self.assertEqual(images.deliver('OK\n'+images._MARK, **self.ctx), 'OK\nMEDIA:/cache/local.png')
        self.assertIsNone(images.deliver(images._MARK, **self.ctx))
        self.open.assert_called_once()
        req = self.open.call_args.args[0]
        self.assertEqual(latest['X-Routewise-Session'], hashlib.sha256(b's').hexdigest())
        self.assertEqual(latest['X-Routewise-Images'], 'png')
        self.assertEqual(req.full_url, ORIGIN+'/v1/worker/live?session='+latest['X-Routewise-Session'])
        self.assertEqual(req.get_header('Accept'), 'image/png')
        self.assertEqual(req.get_header('X-routewise-progress'), latest['X-Routewise-Progress'])
        self.assertEqual(req.get_header('Authorization'), 'Bearer fixture')
        self.cache.assert_called_once_with(self.res.read.return_value, '.png')

    def test_invalid_media_and_network_errors_fail_closed(self):
        for body in (b'bad', b'\x89PNG\r\n\x1a\n'+bytes(images._LIMIT), None):
            images.prepare(**self.args)
            self.res.read.return_value = body
            if body is None:
                self.open.side_effect = OSError('private')
            self.assertEqual(images.deliver('OK\n'+images._MARK, **self.ctx), 'Generated image could not be downloaded.')
        self.cache.assert_not_called()
        self.assertIsNone(images._NoRedirect().redirect_request(None, None, 302, '', {}, ORIGIN))


if __name__ == '__main__':
    unittest.main()
