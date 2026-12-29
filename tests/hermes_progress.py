"""Isolated HTTP driver; loads the repo adapter without an installed Hermes."""
import importlib.util
import json
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from urllib.request import Request

path = Path(__file__).resolve().parents[1] / 'integrations/hermes/routewise/live_events.py'
spec = importlib.util.spec_from_file_location('routewise_live_fixture', path)
assert spec and spec.loader
live = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = live
spec.loader.exec_module(live)
scope = live.ProgressScope('same+fixture&session')


def complete():
    req = Request(live.BASE_URL + '/v1/chat/completions', method='POST', headers={
        **scope.headers(), 'Authorization': 'Bearer ' + live.API_KEY, 'Content-Type': 'application/json',
    }, data=json.dumps({'model': 'auto', 'messages': [{'role': 'user', 'content': 'fixture-private-prompt'}]}).encode())
    with live._OPENER.open(req, timeout=20) as response:
        assert json.load(response)['choices'][0]['message']['content'] == 'FINAL-OK'


with ThreadPoolExecutor(max_workers=1) as pool:
    result = pool.submit(complete)
    seen = []
    for event in live.poll_live_events(scope):
        seen.append(event)
        if event['detail']['calls'] == ['Read']:
            assert not result.done(), 'progress arrived after the completion'
            events, done, after = live.fetch_live_events(scope, event['seq'])
            assert events == [] and done is False and after == event['seq']
            print('progress before final', flush=True)
    result.result()
    assert [e['detail']['calls'] for e in seen] == [['Read'], []]
    assert seen[-1]['detail']['finished'] == [{'name': 'Read', 'failed': False}]
    assert not any(word in json.dumps(seen) for word in ['fixture-private', 'FINAL-OK', scope._nonce, live.API_KEY])
    assert live.fetch_live_events(scope, seen[-1]['seq']) == ([], True, seen[-1]['seq'])
    print('cursor and done verified')
