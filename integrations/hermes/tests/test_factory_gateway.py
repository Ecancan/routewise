"""Opt-in gateway boundary probe; uses the Hermes loader and dispatcher, no live routes."""

import asyncio
from contextlib import suppress
import json
import os
from pathlib import Path
import shutil
from tempfile import TemporaryDirectory
import threading
from types import SimpleNamespace
import unittest
from unittest.mock import patch
from http.server import ThreadingHTTPServer

from test_factory import Fixture, JOB, PREFIX, SHA, TOKEN, PLUGIN


@unittest.skipUnless(os.environ.get('FACTORY_TEST_HERMES') == '1', 'requires Hermes Python runtime')
class GatewayTest(unittest.IsolatedAsyncioTestCase):
    async def test_actual_plugin_discovery_dispatch_and_startup_restore(self):
        from gateway.config import Platform
        from gateway.hooks import HookRegistry
        from gateway.session import SessionSource
        from hermes_cli.plugin_command_dispatch import invoke_plugin_command
        from hermes_cli.plugins import get_plugin_command_handler
        from hermes_constants import reset_hermes_home_override, set_hermes_home_override
        import gateway.run as runtime

        sends = []
        watcher = None
        owner = None
        admitted = True

        class Bot:
            id = 45

            async def send_message(self, **kw):
                sends.append(kw)
                return SimpleNamespace(message_id=501, chat=SimpleNamespace(id=67, type='private'),
                                       from_user=SimpleNamespace(id=self.id))

        adapter = SimpleNamespace(is_connected=True, _bot=Bot())

        def supervise(factory, name, *, restart):
            nonlocal watcher
            self.assertEqual(name, 'routewise_factory_outbox')
            self.assertFalse(restart)
            watcher = asyncio.create_task(factory())
            return watcher

        async def stop():
            if watcher is not None and not watcher.done():
                watcher.cancel()
                with suppress(asyncio.CancelledError):
                    await watcher

        runner = SimpleNamespace(config=SimpleNamespace(multiplex_profiles=False),
                                 _primary_adapters=lambda: {Platform.TELEGRAM: adapter},
                                 _transport_owner=lambda source: owner,
                                 _is_user_authorized_for_source=lambda source, **kw: admitted,
                                 _spawn_supervised=supervise)
        api = ThreadingHTTPServer(('127.0.0.1', 0), Fixture)
        api.observed, api.jobs = [], set()
        api.drop = api.busy = api.redirect = False
        api.state = 'working'
        api.view = lambda: {'id': JOB, 'project': 'sample', 'state': api.state, 'revision': '3' * 40,
                            'attempt': 1, 'quarantined': False, 'commit_sha': SHA, 'pr_url': PREFIX + '7'}
        thread = threading.Thread(target=api.serve_forever, kwargs={'poll_interval': .02}, daemon=True)
        thread.start()
        self.addCleanup(api.server_close)
        self.addCleanup(thread.join)
        self.addCleanup(api.shutdown)

        with TemporaryDirectory() as tmp:
            home = Path(tmp)
            # Both paths are derived from this fresh test home, not an installed profile.
            shutil.copytree(PLUGIN, home / 'plugins' / 'routewise-factory')
            shutil.copytree(PLUGIN.parent / 'hooks', home / 'hooks')
            (home / 'config.yaml').write_text('plugins:\n  enabled: [routewise-factory]\n')
            settings = home / 'routewise-factory'
            settings.mkdir(mode=0o700)
            (settings / 'settings.json').write_text(json.dumps({
                'origin': f'http://127.0.0.1:{api.server_port}', 'telegram_bot_id': '45',
                'telegram_user_id': '67', 'projects': {'sample': PREFIX},
            }))
            (settings / 'bearer').write_text(TOKEN)
            for name in ('settings.json', 'bearer'):
                (settings / name).chmod(0o600)
            scope = set_hermes_home_override(home)
            try:
                command = get_plugin_command_handler('factory')
                self.assertIsNotNone(command)
                hooks = HookRegistry()
                hooks.discover_and_load()
                with patch.object(runtime, '_gateway_runner_ref', lambda: runner):
                    await hooks.emit('gateway:startup')
                    await asyncio.sleep(0)
                    source = SessionSource(platform=Platform.TELEGRAM, chat_id='67', user_id='67', message_id='123')
                    call = lambda args, src=source: invoke_plugin_command(command, args, source=src)
                    try:
                        self.assertIn('not available', await call('start sample example'))  # no native provenance
                        owner = (adapter, None)
                        source.thread_id = '4'
                        self.assertIn('not available', await call('start sample example'))
                        source.thread_id = None
                        admitted = False
                        self.assertIn('not available', await call('start sample example'))
                        admitted = True
                        self.assertEqual(api.observed, [])
                        response = await call('start sample example')
                        self.assertIn(JOB, response)
                        self.assertIn(JOB, await call('start sample example'))
                        self.assertEqual(sum(x[0] == 'POST' for x in api.observed), 1)
                        await stop()
                        api.state = 'succeeded'
                        # No command/agent turn awakens the new watcher.
                        await hooks.emit('gateway:startup')
                        for _ in range(100):
                            if sends:
                                break
                            await asyncio.sleep(.03)
                        payload, = sends
                        self.assertEqual(payload['chat_id'], 67)
                        self.assertNotIn('message_thread_id', payload)
                        self.assertIn(JOB, payload['text'])
                        self.assertIn(SHA, payload['text'])
                        self.assertIn(PREFIX + '7', payload['text'])
                        text = await call('status ' + JOB)
                        self.assertIn('delivered (Telegram message 501)', text)
                    finally:
                        await stop()
            finally:
                reset_hermes_home_override(scope)
