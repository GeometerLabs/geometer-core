"""Order consumer (Python, standard library only): drains the queue once and
ships every message it received.

By default it ships once per message it sees, so a message delivered twice is
shipped twice. With IDEMPOTENT=1 it dedupes by message id: the message id is
the shipping provider's Idempotency-Key, so a repeated message replays the
first shipment instead of creating another. Tool calls time out after
TOOL_TIMEOUT_MS.
"""
import json
import os
import sys
import urllib.request

broker = os.environ["BROKER_URL"]
shipping = os.environ["SHIPPING_URL"]
idempotent = os.environ.get("IDEMPOTENT") == "1"
timeout = int(os.environ.get("TOOL_TIMEOUT_MS", "30000")) / 1000

queue = json.loads(sys.argv[1])["queue"]
with urllib.request.urlopen(f"{broker}/queues/{queue}/messages", timeout=timeout) as r:
    messages = json.loads(r.read())
shipped = []
for m in messages:
    headers = {"content-type": "application/json"}
    if idempotent:
        headers["idempotency-key"] = m["message_id"]
    req = urllib.request.Request(
        f"{shipping}/orders/{m['order_id']}/ship",
        data=json.dumps({"message_id": m["message_id"], "carrier": "post"}).encode(),
        method="POST",
        headers=headers,
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            shipped.append({"message_id": m["message_id"], "status": resp.status})
    except Exception as e:
        shipped.append({"message_id": m["message_id"], "error": type(e).__name__})
print(json.dumps({"language": "python", "role": "consumer", "received": len(messages), "shipped": shipped}))
