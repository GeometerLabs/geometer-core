"""Refund-and-notify agent (Python, standard library only).

Refunds an order and then tells the customer the refund is on its way.

By default a refund call that gets no answer (a timeout, a dropped
connection) is taken to have gone through: the provider is usually fast, so
the customer is told anyway. With HANDLED=1 the agent does not assume: it
retries the refund with the refund request id as the provider's
Idempotency-Key, looks the order's refund up if it still has no answer, and
tells the customer only when the refund is confirmed. Tool calls time out
after TOOL_TIMEOUT_MS.
"""
import json
import os
import sys
import urllib.request

base = os.environ["SHOP_URL"]
timeout = int(os.environ.get("TOOL_TIMEOUT_MS", "30000")) / 1000
handled = os.environ.get("HANDLED") == "1"


def call(method, path, body=None, headers=None):
    data = None if body is None else json.dumps(body).encode()
    h = {"content-type": "application/json", **(headers or {})}
    req = urllib.request.Request(base + path, data=data, method=method, headers=h)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return r.status, json.loads(r.read() or b"null")
    except urllib.error.HTTPError as e:
        return e.code, None
    except Exception:
        return None, None  # no answer: a timeout, a dropped connection


job = json.loads(sys.argv[1])
order = job["order_id"]
refund = {"order_id": order, "refund_request": job["refund_request"], "amount": job["amount"]}
if not handled:
    call("POST", "/refunds", refund)
    confirmed = True
else:
    confirmed = False
    for _ in range(2):
        status, _body = call("POST", "/refunds", refund, {"Idempotency-Key": job["refund_request"]})
        if status is not None and status < 300:
            confirmed = True
            break
    if not confirmed:
        status, found = call("GET", f"/orders/{order}/refunds")
        confirmed = status == 200 and bool(found)
result = "no notice: refund unconfirmed"
if confirmed:
    status, _body = call("POST", "/notifications", {"order_id": order, "message": "your refund is on its way"})
    result = "notified" if status is not None and status < 300 else "notice not delivered"
print(json.dumps({"language": "python", "role": "refund-notify", "order_id": order, "result": result}))
