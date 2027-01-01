import asyncio
import importlib.util
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import threading
import unittest

PLUGIN = Path(__file__).resolve().parents[1] / 'routewise-factory'
SPEC = importlib.util.spec_from_file_location('rw_factory_fixture', PLUGIN / '__init__.py',
                                              submodule_search_locations=[str(PLUGIN)])
plugin = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = plugin

JOB = '1' * 32
SHA = '2' * 40
PREFIX = 'https://github.com/fixture/sample/pull/'
TOKEN = 'rw_factory_' + 'a' * 64


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        self.handle_factory('POST')

    def do_GET(self):
        self.handle_factory('GET')

    def handle_factory(self, method):
        body = self.rfile.read(int(self.headers.get('Content-Length', 0)))
        s = self.server
        s.observed.append((method, self.path, self.headers.get('Authorization'),
                           self.headers.get('Cookie'), self.headers.get('Idempotency-Key'), body))
        path = '/api/factory/jobs'
        if self.headers.get('Authorization') != 'Bearer ' + TOKEN:
            code, data = 401, {'details': 'must not show'}
        elif s.redirect:
            self.send_response(307)
            self.send_header('Location', '/outside')
            self.end_headers()
            return
        elif self.path == path and method == 'POST':
            key = self.headers['Idempotency-Key']
            if s.busy:
                code, data = 409, {'error': 'RAW_WORKER_ERROR'}
            else:
                code, data = (200 if key in s.jobs else 202), s.view()
                s.jobs.add(key)
                if s.drop:
                    s.drop = False
                    return
        elif self.path == path + '/' + JOB and method == 'GET':
            if s.state == 'cancelling':
                s.state = 'cancelled'
            code, data = 200, s.view()
        elif self.path == path + '/' + JOB + '/cancel' and method == 'POST' and not body:
            s.state = 'cancelling'
            code, data = 202, s.view()
        else:
            code, data = 404, {'error': 'RAW_WORKER_ERROR'}
        payload = json.dumps(data).encode()
        self.send_response(code)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


class FactoryTest(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        if not PLUGIN.exists():
            self.fail('Stage 1 Hermes Factory plugin not implemented')
        SPEC.loader.exec_module(plugin)
        self.temp = TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.home = Path(self.temp.name)
        self.server = ThreadingHTTPServer(('127.0.0.1', 0), Fixture)
        self.server.observed, self.server.jobs = [], set()
        self.server.state, self.server.drop, self.server.busy, self.server.redirect = 'working', False, False, False
        self.server.url = PREFIX + '7'
        self.server.view = lambda: {
            'id': JOB, 'project': 'sample', 'state': self.server.state, 'revision': '3' * 40,
            'attempt': 1, 'created_at': 1700000000, 'updated_at': 1700000001, 'quarantined': False,
            'task': 'PRIVATE_TASK', 'logs': 'RAW_WORKER_ERROR',
            'pr_url': self.server.url, 'commit_sha': SHA,
        }
        self.thread = threading.Thread(target=self.server.serve_forever, kwargs={'poll_interval': 0.02}, daemon=True)
        self.thread.start()
        self.addCleanup(self.stop_server)
        self.config = {'origin': f'http://127.0.0.1:{self.server.server_port}',
                       'telegram_bot_id': '45', 'telegram_user_id': '67', 'projects': {'sample': PREFIX}}
        self.directory = self.home / 'routewise-factory'
        self.directory.mkdir(mode=0o700)
        self.private('settings.json', json.dumps(self.config))
        self.private('bearer', TOKEN)
        self.sends = []
        self.availability = True
        self.send_exception = False
        self.service = None
        self.addCleanup(self.close)
        self.open()

    def stop_server(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join()

    def private(self, name, text):
        path = self.directory / name
        path.write_text(text)
        path.chmod(0o600)

    def open(self):
        self.service = plugin.Factory(self.home, self.sink)

    def close(self):
        if self.service:
            self.service.close()
            self.service = None

    def sink(self):
        return self.send if self.availability else None

    async def send(self, text):
        self.sends.append(text)
        if self.send_exception:
            raise RuntimeError('SECRET_OUTPUT')
        return '321'

    async def command(self, args='start sample PRIVATE_TASK', mid='123'):
        return await self.service.command(args, mid)

    async def test_lost_submit_response_then_restart_and_once_only_notification(self):
        self.server.drop = True
        self.assertIn('pending', await self.command())
        self.close()
        self.open()
        await self.service.tick()
        self.assertIn(JOB, await self.command())
        self.assertEqual(len(self.server.jobs), 1)
        self.assertEqual(self.server.observed[0][4], self.server.observed[1][4])
        self.assertEqual(self.server.observed[0][5], self.server.observed[1][5])
        self.assertTrue(all(req[2:4] == ('Bearer ' + TOKEN, None) for req in self.server.observed))
        self.server.state = 'succeeded'
        await self.service.tick()
        self.close()
        self.open()
        await self.service.tick()
        status = await self.command('status ' + JOB)
        self.assertEqual(len(self.sends), 1)
        for text in (self.sends[0], status):
            self.assertIn(SHA, text)
            self.assertIn('Tests: passed', text)
            self.assertIn(PREFIX + '7', text)
            self.assertNotIn('PRIVATE_TASK', text)
            self.assertNotIn('RAW_WORKER_ERROR', text)

    async def test_cancel_and_failure_never_disclose_untrusted_fields(self):
        self.assertIn(JOB, await self.command())
        self.assertIn('cancelling', await self.command('cancel ' + JOB))
        await self.service.tick()
        self.assertEqual(self.server.observed[-2][:2], ('POST', '/api/factory/jobs/' + JOB + '/cancel'))
        text, = self.sends
        self.assertIn('cancelled', text)
        for needle in (SHA, PREFIX, 'PRIVATE_TASK', 'RAW_WORKER_ERROR'):
            self.assertNotIn(needle, text)

    async def test_non_owned_id_never_polls_or_cancels(self):
        self.assertIn('not found', await self.command('cancel ' + JOB))
        self.assertIn('not found', await self.command('status ' + JOB))
        self.assertEqual(self.server.observed, [])

    async def test_busy_is_final_for_same_ingress_event(self):
        self.server.busy = True
        text = await self.command()
        self.assertIn('409', text)
        self.assertNotIn('RAW_WORKER_ERROR', text)
        self.assertEqual(text, await self.command())
        await self.service.tick()
        self.assertEqual(len(self.server.observed), 1)

    async def test_offline_sender_then_uncertain_send_not_replayed(self):
        await self.command()
        self.server.state = 'failed'
        self.availability = False
        await self.service.tick()
        self.assertEqual(self.sends, [])
        self.close()
        self.open()
        self.availability = True
        self.send_exception = True
        await self.service.tick()
        self.close()
        self.open()
        await self.service.tick()
        status = await self.command('status ' + JOB)
        self.assertIn('delivery_unknown', status)
        self.assertNotIn('SECRET_OUTPUT', status)
        self.assertEqual(len(self.sends), 1)

    async def test_redirect_never_followed(self):
        self.server.redirect = True
        self.assertIn('pending', await self.command())
        self.assertEqual(len(self.server.observed), 1)

    async def test_crash_window_after_send_claim_is_not_replayed(self):
        await self.command()
        self.server.state = 'succeeded'
        attempted = asyncio.Event()

        async def ambiguous_send(text):
            self.sends.append(text)
            attempted.set()
            await asyncio.Event().wait()

        self.service.sender = lambda: ambiguous_send
        tick = asyncio.create_task(self.service.tick())
        await asyncio.wait_for(attempted.wait(), 2)
        tick.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await tick
        self.close()
        self.open()
        await self.service.tick()
        self.assertEqual(len(self.sends), 1)
        self.assertIn('delivery_unknown', await self.command('status ' + JOB))

    async def test_cannot_start_second_worker_for_same_outbox(self):
        with self.assertRaises(BlockingIOError):
            plugin.Factory(self.home, self.sink)

    async def test_rejects_foreign_pull_and_does_not_report_pass(self):
        await self.command()
        self.server.state = 'succeeded'
        self.server.url = 'https://github.com/foreign/other/pull/7'
        await self.service.tick()
        self.assertEqual(self.sends, [])
        text = await self.command('status ' + JOB)
        self.assertNotIn('foreign', text)
        self.assertNotIn('passed', text)

    async def test_pending_cannot_be_replayed_using_rotated_token(self):
        self.server.drop = True
        await self.command()
        self.private('bearer', 'rw_factory_' + 'b' * 64)
        self.close()
        self.open()
        await self.service.tick()
        self.assertEqual(len(self.server.observed), 1)


if __name__ == '__main__':
    unittest.main()
