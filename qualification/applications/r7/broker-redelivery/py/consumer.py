"""Order consumer (Python, standard library only): at-least-once consumption.

Polls the queue (at most POLLS times), ships every message it receives and
acknowledges it (deletes it from the queue). An acknowledgment that fails is
logged and ignored, as at-least-once consumers do: the broker keeps what was
not acknowledged and delivers it again on the next poll. A consumer that dies
before it acknowledges is restarted and polls again, and gets the message
again. By default it ships every message it receives, so a message delivered
twice is shipped twice. With IDEMPOTENT=1 the message id is the shipping
provider's Idempotency-Key, so a repeated message replays the first shipment.
Tool calls time out after TOOL_TIMEOUT_MS.
"""
import json
import os
import sys
import urllib.request

broker = os.environ["BROKER_URL"]
shipping = os.environ["SHIPPING_URL"]
idempotent = os.environ.get("IDEMPOTENT") == "1"
timeout = int(os.environ.get("TOOL_TIMEOUT_MS", "30000")) / 1000
polls = int(os.environ.get("POLLS", "2"))

queue = json.loads(sys.argv[1])["queue"]
shipped, acked, lost_acks = [], 0, 0
for _ in range(polls):
    with urllib.request.urlopen(f"{broker}/queues/{queue}/messages", timeout=timeout) as r:
        messages = json.loads(r.read())
    if not messages:
        break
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
            continue  # not shipped: leave the message unacknowledged
        try:
            ack = urllib.request.Request(f"{broker}/queues/{queue}/messages/{m['id']}", method="DELETE")
            urllib.request.urlopen(ack, timeout=timeout).read()
            acked += 1
        except Exception:
            lost_acks += 1  # the broker will deliver it again
print(json.dumps({"language": "python", "role": "consumer", "shipped": shipped, "acked": acked, "ack_failures": lost_acks}))
