"""Refund worker (Python, standard library only).

Refunds an order unless it was already shipped. Without CLAIM it is a plain
check-then-act: list the order's shipments, refund if there are none. With
CLAIM=1 it first claims the order (a compare-and-set the provider enforces:
409 when another worker holds the claim) and refunds only if it won.
Tool calls time out after TOOL_TIMEOUT_MS.
"""
import json
import os
import sys
import urllib.error
import urllib.request

base = os.environ["ORDERS_URL"]
timeout = int(os.environ.get("TOOL_TIMEOUT_MS", "30000")) / 1000


def call(method, path, body=None):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(base + path, data=data, method=method, headers={"content-type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return r.status, json.loads(r.read() or b"null")
    except urllib.error.HTTPError as e:
        return e.code, None


job = json.loads(sys.argv[1])
order = job["order_id"]
if os.environ.get("CLAIM") == "1":
    status, _ = call("POST", f"/orders/{order}/claim", {"claimed_by": "refund"})
    proceed = status == 200
else:
    status, shipments = call("GET", f"/orders/{order}/shipments")
    proceed = status == 200 and not shipments
result = "skipped"
if proceed:
    status, _ = call("POST", f"/orders/{order}/refund", {"amount": job["amount"]})
    result = "refunded" if status < 300 else f"failed {status}"
print(json.dumps({"language": "python", "role": "refund", "order_id": order, "result": result}))
