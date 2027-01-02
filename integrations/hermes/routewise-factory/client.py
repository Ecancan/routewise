"""The private Stage 1 API transport and public result projection."""

import hashlib
import http.client
import json
import os
import re
import stat
from urllib.parse import urlsplit

JOBS = '/api/factory/jobs'
PROJECTS = '/api/factory/projects'
IDENTIFIER = re.compile(r'[A-Za-z0-9_-]{1,64}')
HEX_ID = re.compile(r'[0-9a-f]{32}')
GIT_SHA = re.compile(r'(?:[0-9a-f]{40}|[0-9a-f]{64})')
NUMBER = re.compile(r'[1-9][0-9]{0,19}')
PR_PREFIX = re.compile(r'https://github\.com/[A-Za-z0-9_.-]{1,100}/[A-Za-z0-9_.-]{1,100}/pull/')
REPO = re.compile(r'[A-Za-z0-9_.-]{1,100}/[A-Za-z0-9_.-]{1,100}')
ACTIVE = {'working', 'cancelling', 'publishing'}
FAILURES = {
    'failed': 'Job failed; a passing test result was not confirmed.',
    'cancelled': 'Job cancelled; no PR confirmed.',
    'timed_out': 'Job timed out; no PR confirmed.',
    'interrupted': 'Job interrupted; operator reconciliation may be required.',
    'publication_unknown': 'Publication uncertain; operator must reconcile before any new attempt.',
}


class FactoryError(Exception):
    """Only fixed diagnostic codes, never remote bodies or transport exceptions."""

    def __init__(self, code=0):
        self.code = code
        super().__init__('Factory API unavailable' if not code else f'Factory HTTP {code}')


def digest(text):
    return hashlib.sha256(text.encode('utf-8')).hexdigest()


def secure_fd(path, flags=os.O_RDONLY):
    fd = os.open(path, flags | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600)
    mode = os.fstat(fd)
    if not stat.S_ISREG(mode.st_mode) or mode.st_uid != os.getuid() or stat.S_IMODE(mode.st_mode) != 0o600:
        os.close(fd)
        raise FactoryError()
    return fd


def private_read(path, limit):
    with os.fdopen(secure_fd(path), 'rb') as f:
        data = f.read(limit + 1)
    if len(data) > limit:
        raise FactoryError()
    return data.decode('utf-8')


def allowed_origin(origin):
    # Reject paths, credentials, query, fragment, ambiguous hosts and non-loopback cleartext.
    if not isinstance(origin, str) or not re.fullmatch(
        r'https?://(?:[A-Za-z0-9.-]+|\[::1\])(?::[0-9]{1,5})?', origin
    ):
        return False
    url = urlsplit(origin)
    try:
        return ((url.port is None or url.port > 0) and
                (url.scheme == 'https' or url.hostname in {'127.0.0.1', '::1'}))
    except ValueError:
        return False


class Config:
    def __init__(self, directory):
        attrs = directory.lstat()
        if not stat.S_ISDIR(attrs.st_mode) or attrs.st_uid != os.getuid() or stat.S_IMODE(attrs.st_mode) != 0o700:
            raise FactoryError()
        settings = json.loads(private_read(directory / 'settings.json', 8192))
        required = {'origin', 'telegram_bot_id', 'telegram_user_id'}
        if not isinstance(settings, dict) or settings.keys() not in (required, required | {'projects'}):
            raise FactoryError()
        self.origin = settings['origin']
        self.bot = settings['telegram_bot_id']
        self.user = settings['telegram_user_id']
        self.projects = settings.get('projects')
        if (not allowed_origin(self.origin) or
                not all(isinstance(v, str) and NUMBER.fullmatch(v) for v in (self.bot, self.user)) or
                ('projects' in settings and (not isinstance(self.projects, dict) or not self.projects or
                 not all(IDENTIFIER.fullmatch(k) and isinstance(v, str) and PR_PREFIX.fullmatch(v)
                         for k, v in self.projects.items())))):
            raise FactoryError()
        self.route = digest(f'telegram:{self.bot}:{self.user}')
        self.scope = digest(f'{self.origin}:{self.route}')
        self.directory = directory

    def bearer(self):
        try:
            token = private_read(self.directory / 'bearer', 80).removesuffix('\n')
            if re.fullmatch(r'rw_factory_[0-9a-f]{64}', token):
                return token
        except (OSError, ValueError):
            pass
        raise FactoryError(401)


def request(config, token, method, path, expected, payload=None, key=None):
    """No environment proxy, cookie jar, redirects, inference fallback, or log output."""
    url = urlsplit(config.origin)
    transport = http.client.HTTPSConnection if url.scheme == 'https' else http.client.HTTPConnection
    conn = transport(url.hostname, url.port, timeout=5)
    try:
        headers = {'Authorization': 'Bearer ' + token, 'Accept': 'application/json'}
        if key is not None:
            headers.update({'Content-Type': 'application/json', 'Idempotency-Key': key})
        body = json.dumps(payload, ensure_ascii=False).encode('utf-8') if payload is not None else None
        conn.request(method, path, body, headers)
        with conn.getresponse() as reply:
            if reply.status not in expected:
                raise FactoryError(reply.status)
            limit = 32768 if path == PROJECTS else 8192
            data = reply.read(limit + 1)
            if len(data) > limit or reply.getheader('Content-Encoding', 'identity') != 'identity':
                raise FactoryError()
            return json.loads(data)
    except (OSError, ValueError, http.client.HTTPException, RecursionError):
        raise FactoryError() from None
    finally:
        conn.close()


def project_catalog(value):
    entries = value.get('projects') if isinstance(value, dict) else None
    if not isinstance(entries, list) or len(entries) > 64:
        raise FactoryError()
    result = {}
    for entry in entries:
        if not isinstance(entry, dict):
            raise FactoryError()
        slug, repo = entry.get('project'), entry.get('repository')
        if (not isinstance(slug, str) or not IDENTIFIER.fullmatch(slug) or slug in result
                or not isinstance(repo, str) or not REPO.fullmatch(repo)
                or any(part in {'.', '..'} for part in repo.split('/'))):
            raise FactoryError()
        result[slug] = repo
    return result


def resolve_project(catalog, hint):
    if hint in catalog:
        return hint, catalog[hint]
    matches = [(slug, repo) for slug, repo in catalog.items() if repo.lower() == hint.lower()]
    if len(matches) != 1:
        raise FactoryError(409 if matches else 404)
    return matches[0]


def view(value, project, prefix, expected_id=None):
    if isinstance(value, dict):
        jid, state, attempt, quarantined = (value.get(k) for k in ('id', 'state', 'attempt', 'quarantined'))
        if (isinstance(jid, str) and HEX_ID.fullmatch(jid) and (expected_id is None or jid == expected_id)
                and value.get('project') == project and isinstance(state, str)
                and state in (ACTIVE | FAILURES.keys() | {'succeeded'})
                and type(attempt) is int and 0 <= attempt <= 4 and type(quarantined) is bool):
            result = {'id': jid, 'project': project, 'state': state, 'attempt': attempt, 'quarantined': quarantined}
            if state == 'succeeded':
                url, sha = value.get('pr_url'), value.get('commit_sha')
                rev = value.get('revision')
                if (quarantined or not isinstance(url, str) or not url.startswith(prefix)
                        or not NUMBER.fullmatch(url[len(prefix):]) or not isinstance(sha, str)
                        or not GIT_SHA.fullmatch(sha) or not sha.strip('0') or not isinstance(rev, str)
                        or not GIT_SHA.fullmatch(rev.lower()) or len(rev) != len(sha) or attempt < 1):
                    raise FactoryError()
                result.update(outcome='pr_opened', commit_sha=sha, pr_url=url)
            return result
    raise FactoryError()


def display(result):
    state = result['state']
    lines = [f"Factory {result['id']} ({result['project']}): {state}", f"Attempt: {result['attempt']}"]
    if state == 'succeeded':
        lines.extend(('Tests: passed', 'Tested SHA: ' + result['commit_sha'], 'PR: ' + result['pr_url'],
                      'Publication: PR opened; Factory did not merge or deploy.'))
    elif state in FAILURES:
        lines.extend(('Tests: not confirmed', FAILURES[state]))
    if result['quarantined']:
        lines.append('Runner quarantined; contact the operator.')
    return '\n'.join(lines)
