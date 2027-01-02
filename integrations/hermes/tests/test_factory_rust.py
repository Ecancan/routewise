"""Optional interoperability test against a built Stage 1 Routewise server."""

import asyncio
import hashlib
import json
import os
from pathlib import Path
import re
import socket
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from urllib.request import build_opener, ProxyHandler

from test_factory import PLUGIN, PREFIX, SHA, SPEC, TOKEN, plugin


@unittest.skipUnless(os.environ.get('FACTORY_TEST_ROUTEWISE_BIN'), 'requires built Stage 1 Routewise binary')
class RustBoundaryTest(unittest.IsolatedAsyncioTestCase):
    async def test_scoped_bearer_real_api_and_durable_outbox(self):
        await self.exercise(dynamic=False)

    async def test_discovery_hermes_and_standalone_client_use_same_real_api(self):
        await self.exercise(dynamic=True)

    async def exercise(self, dynamic):
        SPEC.loader.exec_module(plugin)
        binary = Path(os.environ['FACTORY_TEST_ROUTEWISE_BIN']).resolve(strict=True)
        root = Path(os.environ.get('FACTORY_TEST_ROUTEWISE_ROOT', PLUGIN.parents[2])).resolve(strict=True)
        with TemporaryDirectory() as temp:
            home = Path(temp)
            directory = home / 'routewise-factory'
            directory.mkdir(mode=0o700)
            with socket.socket() as reserve:
                reserve.bind(('127.0.0.1', 0))
                port = reserve.getsockname()[1]
            origin = f'http://127.0.0.1:{port}'

            def write(path, value, mode=0o600):
                path.write_text(value if isinstance(value, str) else json.dumps(value))
                path.chmod(mode)

            settings: dict[str, str | dict[str, str]] = {'origin': origin, 'telegram_bot_id': '45', 'telegram_user_id': '67'}
            if not dynamic:
                settings['projects'] = {'sample': PREFIX}
            write(directory / 'settings.json', settings)
            write(directory / 'bearer', TOKEN)
            write(home / 'routewise-token', 'fixture-only-inference-credential')
            owner = '3' * 32
            write(home / 'dashboard-users.json', {'users': {'alice@example.test': {
                'factory_owner_id': owner, 'must_change_password': False}}})
            write(home / 'credentials.json', {hashlib.sha256(TOKEN.encode()).hexdigest(): owner})
            worker = home / 'fixture-worker'
            publication = json.dumps({'outcome': 'published', 'pr_url': PREFIX + '7', 'commit_sha': SHA})
            write(worker, '#!/bin/sh\nset -eu\nIFS= read -r req\n'
                  'printf "%s\\n" "$req" >> "${0%/*}/invocations"\n'
                  'case "$req" in\n'
                  f'*\'"stage":"publish"\'*) printf \'%s\\n\' \'{publication}\' ;;\n'
                  '*\'"task":"failure"\'*) printf \'%s\\n\' \'{"outcome":"failed"}\' ;;\n'
                  '*) printf \'%s\\n\' \'{"outcome":"ready"}\' ;;\nesac\n', 0o700)
            pin = {'worker': str(worker), 'revision': '4' * 40, 'timeout_seconds': 5,
                   'max_fix_attempts': 0, 'pr_url_prefix': PREFIX}
            binding = {'repository': 'fixture/sample', 'repository_id': 11, 'branch': 'main',
                       'connection': 'fixture-app', 'test_policy': 'a' * 64}
            write(home / 'projects.json', {'sample': {**pin, **({'enrollment': binding} if dynamic else {})}})
            proc = subprocess.Popen([str(binary), 'serve', '--port', str(port)], cwd=home, env={
                'PATH': '/usr/bin:/bin', 'HOME': temp, 'HERMES_HOME': temp, 'ROUTEWISE_VAR_DIR': temp,
                'ROUTEWISE_ROOT': str(root), 'ROUTEWISE_FACTORY_PROJECTS': str(home / 'projects.json'),
                'ROUTEWISE_FACTORY_CREDENTIALS': str(home / 'credentials.json'),
            }, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
            self.addCleanup(proc.stderr.close)
            sent = []

            async def sink(text):
                sent.append(text)
                return str(501 + len(sent))

            async def wait_for_notice(service, count):
                for _ in range(200):
                    await service.tick()
                    if len(sent) == count:
                        return sent[-1]
                    await asyncio.sleep(.025)
                self.fail('terminal notice not emitted')

            service = None
            try:
                http = build_opener(ProxyHandler({}))
                for _ in range(200):
                    try:
                        with http.open(origin + '/health', timeout=.1) as response:
                            if response.status == 200:
                                break
                    except OSError:
                        if proc.poll() is not None:
                            self.fail('fixture Routewise process exited: ' + proc.stderr.read().decode(errors='replace'))
                    await asyncio.sleep(.025)
                else:
                    self.fail('fixture Routewise did not become ready')
                if dynamic:
                    store = sqlite3.connect(home / 'factory-pilot' / 'jobs.sqlite3')
                    try:
                        with store:
                            store.execute('INSERT INTO factory_enrollment VALUES(?,?,?,?)', ('sample', json.dumps({
                                'binding': binding, 'base_sha': pin['revision'], 'grants': {'alice@example.test': owner},
                                'enabled': True, 'revision': 1, 'verified_at': 1,
                            }), 'fixture', 1))
                    finally:
                        store.close()
                service = plugin.Factory(home, lambda: sink)
                if dynamic:
                    self.assertIn('sample: fixture/sample', await service.command('projects', '110'))
                hint = 'fixture/sample' if dynamic else 'sample'
                ack = await service.command(f'start {hint} success', '111')
                job = re.search(r'Factory ([0-9a-f]{32})', ack)
                self.assertIsNotNone(job, ack)
                service.close()
                service = plugin.Factory(home, lambda: sink)
                self.assertIn(job[1], await service.command('start sample success', '111'))
                notice = await wait_for_notice(service, 1)
                for field in (job[1], 'Tests: passed', SHA, PREFIX + '7', 'did not merge'):
                    self.assertIn(field, notice)
                await service.command('start sample failure', '112')
                notice = await wait_for_notice(service, 2)
                self.assertIn('Tests: not confirmed', notice)
                self.assertNotIn(PREFIX, notice)
                work = [json.loads(line) for line in (home / 'invocations').read_text().splitlines()]
                self.assertEqual([entry['stage'] for entry in work], ['work', 'publish', 'work'])
                if dynamic:
                    env = {'PATH': '/usr/bin:/bin', 'HOME': temp}
                    def git(*args):
                        return subprocess.run(['git', *args], cwd=temp, env=env, check=True, capture_output=True)
                    git('init', '-q')
                    git('config', '--local', '--add', 'remote.origin.url', 'git@github.com:fixture/sample.git')
                    cli = [sys.executable, '-B', str(PLUGIN / 'submit.py'), '--origin', origin,
                           '--bearer-file', str(directory / 'bearer'), 'start', '--current', '--key', 'cli-one']
                    def submit():
                        return subprocess.run(cli, cwd=temp, env=env, input='harmless fixture',
                                              text=True, capture_output=True, timeout=10)
                    ok = submit()
                    self.assertEqual(ok.returncode, 0, ok.stderr)
                    self.assertRegex(ok.stdout, r'Factory [0-9a-f]{32} \(sample\)')
                    replay = submit()
                    self.assertEqual(replay.returncode, 0, replay.stderr)
                    self.assertEqual(ok.stdout.split()[1], replay.stdout.split()[1])
                    git('config', '--local', '--add', 'remote.origin.url', 'https://github.com/other/fixture.git')
                    rejected = submit()
                    self.assertEqual(rejected.returncode, 1)
                    self.assertIn('HTTP 409', rejected.stderr)
            finally:
                if service is not None:
                    service.close()
                proc.terminate()
                proc.wait(timeout=10)
