"""Private, single-owner Stage 1 submission journal and terminal outbox."""

import asyncio
import fcntl
import json
import logging
import os
import sqlite3
import time

from .client import (ACTIVE, HEX_ID, JOBS, NUMBER, PROJECTS, Config, FactoryError, digest, display,
                     project_catalog, request, resolve_project, secure_fd, view)

LOG = logging.getLogger(__name__)
HELP = ('Use /factory projects, /factory start <project or owner/repo> <task>, /factory status <job-id>, '
        '/factory cancel <job-id>, or /factory request <request-id>.')
REJECTED = {400, 401, 403, 404, 409, 413, 422}
MAX_POSTS = 2  # initial submission plus one recovery with the identical request and credential


class Factory:
    def __init__(self, home, sender):
        directory = home / 'routewise-factory'
        self.config = Config(directory)
        self.sender = sender
        self.lock = asyncio.Lock()
        self.wake = asyncio.Event()
        self.fd = secure_fd(directory / 'outbox.lock', os.O_CREAT | os.O_RDWR)
        self.db = None
        try:
            fcntl.flock(self.fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            os.close(secure_fd(directory / 'outbox.sqlite3', os.O_CREAT | os.O_RDWR))
            self.db = sqlite3.connect(directory / 'outbox.sqlite3')
            self.db.row_factory = sqlite3.Row
            self.db.executescript('''
                PRAGMA synchronous=FULL;
                PRAGMA journal_mode=DELETE;
                PRAGMA secure_delete=ON;
                CREATE TABLE IF NOT EXISTS requests (
                    key TEXT PRIMARY KEY, scope TEXT NOT NULL, project TEXT NOT NULL,
                    prefix TEXT NOT NULL, task TEXT, task_digest TEXT NOT NULL, credential TEXT,
                    created REAL NOT NULL, checked REAL NOT NULL DEFAULT 0,
                    posts INTEGER NOT NULL DEFAULT 0, job TEXT UNIQUE,
                    phase TEXT NOT NULL, result TEXT, receipt TEXT, error INTEGER
                );
                CREATE INDEX IF NOT EXISTS requests_work ON requests(scope, phase, checked);
                UPDATE requests SET phase='delivery_unknown' WHERE phase='sending';
            ''')
        except BaseException:
            self.close()
            raise

    def close(self):
        if self.db is not None:
            self.db.close()
            self.db = None
        if self.fd is not None:
            os.close(self.fd)
            self.fd = None

    def _update(self, sql, *args):
        with self.db:
            self.db.execute(sql, args)

    def _row(self, key):
        return self.db.execute('SELECT * FROM requests WHERE key=?', (key,)).fetchone()

    def _matches(self, row):
        return (row is not None and row['scope'] == self.config.scope and
                (self.config.projects is None or self.config.projects.get(row['project']) == row['prefix']))

    async def _catalog(self, token):
        return project_catalog(await self._api(token, 'GET', PROJECTS, (200,)))

    async def _api(self, token, method, path, statuses, **kw):
        return await asyncio.to_thread(request, self.config, token, method, path, statuses, **kw)

    def _accept(self, row, result):
        phase = 'active' if result['state'] in ACTIVE else 'ready'
        self._update('''UPDATE requests SET job=?, phase=?, result=?, task=NULL,
                        credential=NULL, error=NULL WHERE key=?''',
                     result['id'], phase, json.dumps(result), row['key'])

    def _submit_result(self, row, phase, code):
        if phase == 'pending':
            self._update('UPDATE requests SET error=? WHERE key=?', code, row['key'])
        else:
            self._update('''UPDATE requests SET phase=?, error=?, task=NULL,
                            credential=NULL WHERE key=?''', phase, code, row['key'])

    async def _submit(self, row):
        if time.time() - row['created'] > 600 or row['posts'] >= MAX_POSTS:
            self._submit_result(row, 'held', row['error'])
            return
        try:
            token = self.config.bearer()
        except FactoryError as exc:
            self._submit_result(row, 'held' if row['posts'] else 'rejected', exc.code)
            return
        if digest(token) != row['credential']:
            self._submit_result(row, 'held', 401)
            return
        self._update('UPDATE requests SET posts=posts+1 WHERE key=?', row['key'])
        try:
            raw = await self._api(token, 'POST', JOBS, (200, 202), key=row['key'],
                                  payload={'project': row['project'], 'task': row['task']})
            self._accept(row, view(raw, row['project'], row['prefix']))
        except FactoryError as exc:
            if not row['posts'] and exc.code in REJECTED:
                phase = 'rejected'
            elif row['posts'] or exc.code in REJECTED:
                phase = 'held'
            else:
                phase = 'pending'
            self._submit_result(row, phase, exc.code)

    async def _refresh(self, row, cancel=False):
        try:
            token = self.config.bearer()
            path = JOBS + '/' + row['job'] + ('/cancel' if cancel else '')
            raw = await self._api(token, 'POST' if cancel else 'GET', path, (200, 202) if cancel else (200,))
            self._accept(row, view(raw, row['project'], row['prefix'], row['job']))
        except FactoryError as exc:
            self._update('UPDATE requests SET error=? WHERE key=?', exc.code, row['key'])
            return exc.code
        return None

    @staticmethod
    def _summary(row):
        phase = row['phase']
        if phase == 'rejected':
            extra = '; busy or conflicting request' if row['error'] == 409 else ''
            return f"Factory request rejected (HTTP {row['error']}{extra})."
        if phase in {'pending', 'held'}:
            advice = 'recovering with the same key; do not resubmit' if phase == 'pending' else 'contact the operator; do not resubmit'
            return f"Factory request {row['key']}: {phase} ({advice})."
        text = display(json.loads(row['result']))
        if row['error'] is not None:
            text += '\nLast known state; Factory status could not be verified.'
        if phase != 'active':
            text += '\nNotification: ' + phase
        if row['receipt']:
            text += ' (Telegram message ' + row['receipt'] + ')'
        return text

    async def command(self, raw, message_id):
        args = raw.split(maxsplit=2)
        if not args:
            return HELP
        action = args[0]
        async with self.lock:
            if self.db is None:
                return 'Factory is disabled on this Hermes route.'
            if action == 'projects' and len(args) == 1:
                catalog = await self._catalog(self.config.bearer())
                return ('Available projects (use the project ID):\n' + '\n'.join(
                    f'{slug}: {repo}' for slug, repo in sorted(catalog.items())))[:3900] if catalog else 'No Factory projects available.'
            if action == 'start' and len(args) == 3:
                return await self._start(args[1], args[2], message_id)
            if action == 'request' and len(args) == 2 and HEX_ID.fullmatch(args[1]):
                row = self._row(args[1])
                return self._summary(row) if self._matches(row) else 'Factory request not found.'
            if action in {'status', 'cancel'} and len(args) == 2 and HEX_ID.fullmatch(args[1]):
                row = self.db.execute('SELECT * FROM requests WHERE job=?', (args[1],)).fetchone()
                if not self._matches(row):
                    return 'Factory job not found.'
                if action == 'cancel' and row['phase'] == 'active':
                    code = await self._refresh(row, cancel=True)
                    self.wake.set()
                    if code is not None:
                        return ('Cancel not confirmed; check Factory status.' if not code else
                                f'Cancel not confirmed (HTTP {code}); check Factory status.')
                    row = self._row(row['key'])
                return self._summary(row)
        return HELP

    async def _start(self, project, task, message_id):
        if (('\0' in task) or not task.strip()
                or len(task.encode('utf-8', 'replace')) > 4096 or not NUMBER.fullmatch(message_id)):
            return 'Factory request rejected: unapproved project or invalid task.'
        key = digest(f'{self.config.route}:{message_id}')[:32]
        task_digest = digest(task)
        old = self._row(key)
        if old:
            repo = old['prefix'].removeprefix('https://github.com/').removesuffix('/pull/')
            if (not self._matches(old) or (old['project'] != project and repo.lower() != project.lower())
                    or old['task_digest'] != task_digest):
                return 'Factory request conflicts with the original message; no new job submitted.'
            return self._summary(old)
        unresolved = self.db.execute("SELECT 1 FROM requests WHERE phase IN ('pending','held') LIMIT 1").fetchone()
        if unresolved:
            return 'A Factory submission still needs reconciliation; no new job submitted.'
        try:
            token = self.config.bearer()
        except FactoryError:
            return 'Factory credential unavailable; no job submitted.'
        if self.config.projects is None:
            try:
                project, repo = resolve_project(await self._catalog(token), project)
            except FactoryError as exc:
                if exc.code == 409:
                    return 'Multiple Factory projects match this repository; use an explicit project ID.'
                if exc.code == 404:
                    return 'Factory project unavailable; use /factory projects to check access.'
                raise
            prefix = f'https://github.com/{repo}/pull/'
        else:
            # Older installations can retain their explicit local allowlist during migration.
            prefix = self.config.projects.get(project)
            if prefix is None:
                return 'Factory request rejected: unapproved project or invalid task.'
        self._update('''INSERT INTO requests(key, scope, project, prefix, task, task_digest,
                        credential, created, phase) VALUES(?,?,?,?,?,?,?,?,'pending')''',
                     key, self.config.scope, project, prefix, task,
                     task_digest, digest(token), time.time())
        await self._submit(self._row(key))
        self.wake.set()
        return self._summary(self._row(key))

    async def tick(self):
        keys = [r[0] for r in self.db.execute('''SELECT key FROM requests WHERE scope=?
                AND phase IN ('pending','active','ready') ORDER BY checked LIMIT 8''', (self.config.scope,))]
        for key in keys:
            async with self.lock:
                row = self._row(key)
                self._update('UPDATE requests SET checked=? WHERE key=?', time.time(), key)
                if not self._matches(row):
                    continue
                if row['phase'] == 'pending':
                    # Disable/revocation of the initiating destination also stops unsent work.
                    if self.sender() is not None:
                        await self._submit(row)
                elif row['phase'] == 'active':
                    await self._refresh(row)
                row = self._row(key)
                if row['phase'] == 'ready':
                    await self._deliver(row)

    async def _deliver(self, row):
        send = self.sender()
        if send is None:
            return  # no outbound attempt; safe to try when the exact bot/route is ready
        self._update("UPDATE requests SET phase='sending' WHERE key=?", row['key'])
        try:
            receipt = await asyncio.wait_for(send(display(json.loads(row['result']))), timeout=15)
            if not isinstance(receipt, str) or not NUMBER.fullmatch(receipt):
                raise ValueError('No valid notification receipt')
        except asyncio.CancelledError:
            raise  # durable 'sending' is promoted to 'delivery_unknown' on start
        except Exception:
            self._update("UPDATE requests SET phase='delivery_unknown' WHERE key=?", row['key'])
            LOG.warning('Factory notification outcome unknown; operator readback required.')
        else:
            self._update("UPDATE requests SET phase='delivered', receipt=? WHERE key=?", receipt, row['key'])

    async def run(self):
        while True:
            self.wake.clear()
            await self.tick()
            try:
                await asyncio.wait_for(self.wake.wait(), timeout=15)
            except asyncio.TimeoutError:
                pass
