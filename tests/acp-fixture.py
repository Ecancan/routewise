#!/usr/bin/env python3
"""Deterministic stdio peer for the Rust ACP client test."""
import json
import sys

for line in sys.stdin:
    req = json.loads(line)
    method = req['method']
    if method == 'initialize':
        result = {'protocolVersion': 1}
    elif method == 'session/new':
        result = {'sessionId': 'test', 'models': {'currentModelId': 'other'}}
    elif method == 'session/set_model':
        assert req['params']['modelId'] == 'fixture-model'
        result = {}
    else:
        assert method == 'session/prompt' and req['params']['sessionId'] == 'test'
        for chunk in ['test', ' answer']:
            update = {'sessionUpdate': 'agent_message_chunk', 'content': {'type': 'text', 'text': chunk}}
            print(json.dumps({'jsonrpc':'2.0','method':'session/update','params':{'sessionId':'test','update':update}}))
        result = {'stopReason': 'end_turn'}
    print(json.dumps({'jsonrpc':'2.0','id':req['id'],'result':result}), flush=True)
