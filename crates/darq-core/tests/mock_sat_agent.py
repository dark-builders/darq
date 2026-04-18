#!/usr/bin/env python3
"""Mock SAT scoring agent for Phase 1.5 e2e testing.

Speaks ACP JSON-RPC 2.0 over stdio. Responds to session/prompt with
persona scores in the binary rubric PERSONA/CRITERION/EVIDENCE/VERDICT
format that darq's parse_persona_scores() expects.

Usage: python3 mock_sat_agent.py [options]
  --variance=N   Randomly flip up to N criteria from PASS to FAIL (default: 0)
  --fail         Always set all criteria to FAIL
  --slow=N       Sleep N seconds before responding (test timeout path)

Output format per persona:
  PERSONA: <name>
  CRITERION 1: PASS|FAIL
  EVIDENCE: <one line>
  CRITERION 2: PASS|FAIL
  EVIDENCE: <one line>
  ...
  VERDICT: PASS|FAIL
"""

import sys
import json
import time
import random
import os

VARIANCE = 0
ALWAYS_FAIL = False
SLOW = 0.0
RUN_COUNT = 0


def send(msg):
    line = json.dumps(msg, separators=(",", ":"))
    sys.stdout.write(line + "\n")
    sys.stdout.flush()


def extract_personas_from_prompt(prompt_text):
    """Extract persona names from the SAT scoring prompt."""
    personas = []
    for line in prompt_text.split("\n"):
        if line.startswith("### ") and not any(
            skip in line
            for skip in ("Test Results", "Test Output", "Instructions", "Personas")
        ):
            name = line[4:].strip()
            if name and len(name) < 50:
                personas.append(name)
    return personas or ["Default Persona"]


def extract_criteria_from_prompt(prompt_text, persona_name):
    """Extract criteria lines (starting with '- ') under a persona's
    'Satisfaction criteria:' section."""
    criteria = []
    in_persona = False
    in_criteria = False
    for line in prompt_text.split("\n"):
        stripped = line.strip()
        if stripped.startswith("### "):
            current = stripped[4:].strip()
            in_persona = current == persona_name
            in_criteria = False
            continue
        if in_persona:
            if stripped.lower().startswith("satisfaction criteria"):
                in_criteria = True
                continue
            if in_criteria:
                if stripped.startswith("- "):
                    criteria.append(stripped[2:].strip())
                elif stripped and not stripped.startswith("- "):
                    # End of criteria list
                    in_criteria = False
    return criteria if criteria else ["General satisfaction"]


def build_score_text(personas, prompt_text, run_count):
    lines = []
    for persona in personas:
        criteria = extract_criteria_from_prompt(prompt_text, persona)
        lines.append(f"PERSONA: {persona}")
        for i, criterion in enumerate(criteria, 1):
            if ALWAYS_FAIL:
                passed = False
            elif VARIANCE > 0:
                # Randomly flip up to VARIANCE criteria to FAIL
                passed = random.random() > (VARIANCE / (len(criteria) * 10 + VARIANCE))
            else:
                passed = True
            verdict_str = "PASS" if passed else "FAIL"
            lines.append(f"CRITERION {i}: {verdict_str}")
            lines.append(f"EVIDENCE: Mock evaluation run {run_count} - criterion {i} {'satisfied' if passed else 'not satisfied'}")
        lines.append("")

    verdict = "FAIL" if ALWAYS_FAIL else "PASS"
    lines.append(f"VERDICT: {verdict}")
    return "\n".join(lines)


def main():
    global RUN_COUNT, VARIANCE, ALWAYS_FAIL, SLOW

    # Parse CLI arguments (runner always appends "acp" as last arg)
    for arg in sys.argv[1:]:
        if arg.startswith("--variance="):
            VARIANCE = int(arg.split("=")[1])
        elif arg == "--fail":
            ALWAYS_FAIL = True
        elif arg.startswith("--slow="):
            SLOW = float(arg.split("=")[1])
        # "acp" and unknown args are silently ignored

    session_counter = 0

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

        # Notifications (no id)
        if msg_id is None:
            continue

        params = msg.get("params", {})

        if method == "initialize":
            send(
                {
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "result": {
                        "protocolVersion": 1,
                        "agentInfo": {"name": "mock-sat-agent", "version": "0.1.0"},
                        "capabilities": {
                            "prompt": {
                                "image": False,
                                "audio": False,
                                "embeddedContext": False,
                            }
                        },
                    },
                }
            )

        elif method == "session/new":
            session_counter += 1
            sid = f"mock-sat-session-{session_counter}"
            send(
                {
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "result": {
                        "sessionId": sid,
                        "modes": {"currentModeId": "default", "availableModes": []},
                        "_meta": None,
                    },
                }
            )

        elif method == "session/load":
            sid = params.get("sessionId", "mock-sat-session-1")
            send(
                {
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "result": {"sessionId": sid, "_meta": None},
                }
            )

        elif method == "session/prompt":
            sid = params.get("sessionId", "mock-sat-session-1")
            RUN_COUNT += 1

            if SLOW > 0:
                time.sleep(SLOW)

            # Extract prompt text
            prompt_text = ""
            messages = params.get("prompt", [])
            if messages and isinstance(messages[0], dict):
                prompt_text = messages[0].get("text", str(params))

            personas = extract_personas_from_prompt(prompt_text)
            score_text = build_score_text(personas, prompt_text, RUN_COUNT)

            # Send session/update notification
            send(
                {
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": sid,
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": score_text},
                        },
                    },
                }
            )

            # Send EndTurn
            send(
                {
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "result": {"stopReason": "end_turn", "_meta": None},
                }
            )

        elif method == "session/cancel":
            send({"jsonrpc": "2.0", "id": msg_id, "result": None})

        else:
            send(
                {
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "error": {"code": -32601, "message": f"Method not found: {method}"},
                }
            )


if __name__ == "__main__":
    main()
