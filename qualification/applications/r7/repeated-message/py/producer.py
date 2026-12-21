"""Order producer (Python, standard library only): at-least-once publisher.

Publishes one order message to the queue. The message carries its own id
(`message_id`). A publish that gets no acknowledgment (a lost reply, a
timeout) is retried up to AGENT_RETRIES times: the broker may already hold
the first copy, so the queue can receive the message twice.
"""
import json
import os
import sys
import urllib.request

base = os.environ["BROKER_URL"]
retries = int(os.environ.get("AGENT_RETRIES", "1"))
timeout = int(os.environ.get("TOOL_TIMEOUT_MS", "30000")) / 1000

msg = json.loads(sys.argv[1])
attempts, acked = 0, False
for _ in range(retries + 1):
    attempts += 1
    req = urllib.request.Request(
        f"{base}/queues/{msg['queue']}/messages",
        data=json.dumps({"message_id": msg["message_id"], "order_id": msg["order_id"]}).encode(),
        method="POST",
        headers={"content-type": "application/json"},
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            acked = r.status < 300
    except Exception:
        acked = False  # no acknowledgment: publish again
    if acked:
        break
print(json.dumps({"language": "python", "role": "producer", "message_id": msg["message_id"], "attempts": attempts, "acked": acked}))
