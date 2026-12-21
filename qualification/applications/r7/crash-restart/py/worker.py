"""Refund worker (Python, standard library only) that survives a restart.

Refunds one order and records a durable local receipt of it. When it starts it
first looks for its own receipt: a request it already recorded is not
refunded again. A process that dies between the provider's commit and the
receipt has nothing recorded, so the restarted process starts the refund from
scratch. By default it then redispatches the refund blindly; with RECONCILE=1
it first looks the order's refund up at the provider (a receipt lookup) and,
when the provider already holds it, only records the receipt. Tool calls time
out after TOOL_TIMEOUT_MS.
"""
import json
import os
import sys
import urllib.request

payments = os.environ["PAYMENTS_URL"]
receipts = os.environ["RECEIPTS_URL"]
timeout = int(os.environ.get("TOOL_TIMEOUT_MS", "30000")) / 1000


def call(base, method, path, body=None):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(base + path, data=data, method=method, headers={"content-type": "application/json"})
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.loads(r.read() or b"null")


job = json.loads(sys.argv[1])
order, request = job["order_id"], job["refund_request"]
if call(receipts, "GET", f"/receipts/{request}"):
    print(json.dumps({"language": "python", "role": "refund", "request": request, "result": "already recorded"}))
    sys.exit(0)
result = "refunded"
if os.environ.get("RECONCILE") == "1" and call(payments, "GET", f"/orders/{order}/refunds"):
    result = "found at the provider"
else:
    call(payments, "POST", "/refunds", {"order_id": order, "refund_request": request, "amount": job["amount"]})
call(receipts, "POST", "/receipts", {"request": request, "order_id": order})
print(json.dumps({"language": "python", "role": "refund", "request": request, "result": result}))
