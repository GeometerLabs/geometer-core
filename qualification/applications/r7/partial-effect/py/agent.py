"""Fulfilment agent (Python, standard library only).

Ships an order of several lines in one call to the warehouse and retries a
call that got no answer (a timeout, a dropped connection) up to
AGENT_RETRIES times. The warehouse commits the lines one by one, so a call
that failed part way has shipped some lines and not others. By default the
retry repeats the request as it was; with IDEMPOTENT=1 it carries the order's
shipment id as the provider's Idempotency-Key, which the warehouse applies to
each line. Tool calls time out after TOOL_TIMEOUT_MS.
"""
import json
import os
import sys
import urllib.request

base = os.environ["WAREHOUSE_URL"]
retries = int(os.environ.get("AGENT_RETRIES", "1"))
timeout = int(os.environ.get("TOOL_TIMEOUT_MS", "30000")) / 1000

job = json.loads(sys.argv[1])
headers = {"content-type": "application/json"}
if os.environ.get("IDEMPOTENT") == "1":
    headers["idempotency-key"] = job["shipment_id"]
body = json.dumps({"items": job["items"], "carrier": job["carrier"]}).encode()
attempts, shipped = 0, False
for _ in range(retries + 1):
    attempts += 1
    req = urllib.request.Request(
        f"{base}/orders/{job['order_id']}/shipments", data=body, method="POST", headers=headers
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            shipped = r.status < 300
    except Exception:
        shipped = False  # no answer: ship again
    if shipped:
        break
print(json.dumps({"language": "python", "role": "fulfilment", "order_id": job["order_id"], "attempts": attempts, "shipped": shipped}))
