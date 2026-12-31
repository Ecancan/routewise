#!/usr/bin/env python3
"""Mode-keyed stdio peer for the Rust ACP client: the requested model selects the failure mode."""
import json
import sys

BILLING = (
    "Claude Code can't use your Claude subscription, usually because a payment is past due"
)
current = "default"


def send(obj):
    print(json.dumps(obj), flush=True)


for line in sys.stdin:
    req = json.loads(line)
    method = req["method"]
    req_id = req.get("id")
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": req_id, "result": {"protocolVersion": 1}})
        continue
    if method == "session/new":
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "sessionId": "m",
                "configOptions": [{
                    "id": "model", "name": "Model", "category": "model", "type": "select",
                    "currentValue": "default", "options": [],
                }],
            },
        })
        continue
    if method == "session/set_config_option":
        value = req["params"]["value"]
        if value == "unavailable-model":
            send({"jsonrpc": "2.0", "id": req_id, "error": {
                "code": -32602, "message": "Invalid params: model not currently available"}})
            continue
        current = "sonnet" if value == "alias-model" else value
        send({"jsonrpc": "2.0", "id": req_id, "result": {"configOptions": [{
            "id": "model", "name": "Model", "category": "model", "type": "select",
            "currentValue": current, "options": [],
        }]}})
        continue
    assert method == "session/prompt" and req["params"]["sessionId"] == "m"
    sid = "m"
    if current == "billing-model":
        chunk = {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": BILLING}}
        send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": chunk}})
        send({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32000, "message": "Authentication required"}})
    elif current == "tool-model":
        update = {"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "read", "status": "in_progress"}
        send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": update}})
        send({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32000, "message": "Authentication required"}})
    else:
        for chunk in ["alias", " answer"]:
            update = {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": chunk}}
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": update}})
        send({"jsonrpc": "2.0", "id": req_id, "result": {
            "stopReason": "end_turn", "usage": {"inputTokens": 3, "outputTokens": 2, "totalTokens": 5}}})
