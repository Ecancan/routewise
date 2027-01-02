"""Standalone stdlib Factory client; no Hermes runtime or model credentials."""
import argparse
from pathlib import Path
import re
import subprocess
import sys
from types import SimpleNamespace

from client import (FactoryError, HEX_ID, IDENTIFIER, JOBS, PROJECTS, allowed_origin,
                    display, private_read, project_catalog, request, resolve_project, view)


def current_repo():
    # Only explicit local origin entries; no URL rewriting, network or shell.
    result = subprocess.run(['git', 'config', '--local', '--no-includes', '--get-all', 'remote.origin.url'],
                            capture_output=True, timeout=3, check=False)
    rows = result.stdout.decode('ascii').splitlines()
    if result.returncode or len(rows) != 1:
        raise FactoryError(409)
    match = re.fullmatch(r'(?:https://github\.com/|git@github\.com:|ssh://git@github\.com/)'
                         r'([A-Za-z0-9_.-]{1,100}/[A-Za-z0-9_.-]{1,100}?)(?:\.git)?', rows[0])
    if not match:
        raise FactoryError(409)
    return match[1]


def main():
    parser = argparse.ArgumentParser(description='Submit to an enrolled Routewise Factory project')
    parser.add_argument('--origin', required=True)
    parser.add_argument('--bearer-file', required=True, type=Path)
    subs = parser.add_subparsers(dest='action', required=True)
    subs.add_parser('projects')
    for action in ('start', 'status', 'cancel'):
        command = subs.add_parser(action)
        selector = command.add_mutually_exclusive_group(required=True)
        selector.add_argument('--project', help='Project ID or exact owner/repo')
        selector.add_argument('--current', action='store_true', help='Resolve the single local GitHub origin through the authorized catalog')
        if action == 'start':
            command.add_argument('--key', required=True, help='Reuse the same key and task when retrying')
        else:
            command.add_argument('job')
    args = parser.parse_args()
    try:
        if not allowed_origin(args.origin):
            raise FactoryError(400)
        token = private_read(args.bearer_file, 80).removesuffix('\n')
        if not re.fullmatch(r'rw_factory_[0-9a-f]{64}', token):
            raise FactoryError(401)
        config = SimpleNamespace(origin=args.origin)
        catalog = project_catalog(request(config, token, 'GET', PROJECTS, (200,)))
        if args.action == 'projects':
            for slug, repo in sorted(catalog.items()):
                print(f'{slug}\t{repo}')
            return 0
        project, repo = resolve_project(catalog, current_repo() if args.current else args.project)
        prefix = f'https://github.com/{repo}/pull/'
        if args.action == 'start':
            task = sys.stdin.buffer.read(4097).decode('utf-8')
            if len(task.encode('utf-8')) > 4096 or not task.strip() or '\0' in task or not IDENTIFIER.fullmatch(args.key):
                raise FactoryError(400)
            raw = request(config, token, 'POST', JOBS, (200, 202), {'project': project, 'task': task}, args.key)
            result = view(raw, project, prefix)
        else:
            if not HEX_ID.fullmatch(args.job):
                raise FactoryError(400)
            cancel = args.action == 'cancel'
            raw = request(config, token, 'POST' if cancel else 'GET',
                          JOBS + '/' + args.job + ('/cancel' if cancel else ''), (200, 202) if cancel else (200,))
            result = view(raw, project, prefix, args.job)
        print(display(result))
        return 0
    except FactoryError as error:
        print(error, file=sys.stderr)
    except (OSError, ValueError, subprocess.SubprocessError):
        print('Factory client input unavailable', file=sys.stderr)
    return 1


if __name__ == '__main__':
    sys.exit(main())
