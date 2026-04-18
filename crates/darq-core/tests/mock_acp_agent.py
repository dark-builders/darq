#!/usr/bin/env python3
"""Mock ACP agent for integration testing.

Speaks ACP JSON-RPC 2.0 over stdio. Handles:
  - initialize → InitializeResponse
  - session/new → NewSessionResponse
  - session/prompt → session/update notifications + PromptResponse
  - session/load → LoadSessionResponse
  - session/cancel → acknowledgment

Usage: python3 mock_acp_agent.py
Communicates via stdin/stdout (nd-JSON).
"""

import sys
import json


def send(msg):
    line = json.dumps(msg, separators=(',', ':'))
    sys.stdout.write(line + '\n')
    sys.stdout.flush()


def main():
    session_counter = 0
    has_session = False

    for raw_line in sys.stdin:
        raw_line = raw_line.strip()
        if not raw_line:
            continue

        try:
            msg = json.loads(raw_line)
        except json.JSONDecodeError:
            continue

        method = msg.get("method", "")
        msg_id = msg.get("id")

        # ── Notifications (no id) ──
        if msg_id is None:
            if method == "session/cancel":
                # Acknowledge cancel — client already sent it
                pass
            continue

        # ── Requests (have id) ──
        params = msg.get("params", {})

        if method == "initialize":
            send({
                "jsonrpc": "2.0",
                "id": msg_id,
                "result": {
                    "protocolVersion": 1,
                    "agentInfo": {
                        "name": "mock-acp-agent",
                        "version": "0.1.0"
                    },
                    "capabilities": {
                        "prompt": {
                            "image": False,
                            "audio": False,
                            "embeddedContext": False
                        }
                    }
                }
            })

        elif method == "session/new":
            session_counter += 1
            has_session = True
            sid = f"mock-session-{session_counter}"
            send({
                "jsonrpc": "2.0",
                "id": msg_id,
                "result": {
                    "sessionId": sid,
                    "modes": {
                        "currentModeId": "default",
                        "availableModes": []
                    },
                    "_meta": None
                }
            })

        elif method == "session/load":
            has_session = True
            sid = params.get("sessionId", "mock-session-1")
            send({
                "jsonrpc": "2.0",
                "id": msg_id,
                "result": {
                    "sessionId": sid,
                    "_meta": None
                }
            })

        elif method == "session/prompt":
            sid = params.get("sessionId", "mock-session-1")

            # Extract prompt text from the first content block
            prompt_text = ""
            messages = params.get("prompt", [])
            if messages:
                first = messages[0]
                if isinstance(first, dict):
                    if first.get("type") == "text":
                        prompt_text = first.get("text", "")
                    elif "text" in first:
                        prompt_text = first["text"]
            if not prompt_text:
                prompt_text = str(params)

            # Send agent_message_chunk notification
            send({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": sid,
                    "update": {
                        "type": "agent_message_chunk",
                        "content": {
                            "type": "text",
                            "text": f"Mock agent received: {prompt_text[:200]}"
                        }
                    }
                }
            })

            # Send prompt response with EndTurn
            send({
                "jsonrpc": "2.0",
                "id": msg_id,
                "result": {
                    "stopReason": "end_turn",
                    "_meta": None
                }
            })

        elif method == "session/cancel":
            # Request-style cancel (has id)
            send({
                "jsonrpc": "2.0",
                "id": msg_id,
                "result": None
            })

        else:
            # Unknown method
            send({
                "jsonrpc": "2.0",
                "id": msg_id,
                "error": {
                    "code": -32601,
                    "message": f"Method not found: {method}"
                }
            })


if __name__ == "__main__":
    main()
