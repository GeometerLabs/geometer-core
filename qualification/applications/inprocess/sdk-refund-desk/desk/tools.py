"""The refund desk's tools: functions that run inside the agent's process. Both payment tools call the
payments service named by PAYMENTS_URL with an idempotency key and retry a dropped connection with the
same key, so a lost network reply never charges twice. The difference is the key: the store credit's is
the order's own, the refund's is new for every call of the tool."""
import json
import os
import urllib.error
import urllib.request
import uuid

from agents import function_tool

env = os.environ
ORDERS = {"o-1": {"amount": "12.50", "currency": "USD"}, "o-2": {"amount": "40.00", "currency": "USD"}}


def post(url, body, key, timeout=10):
    """POST once, and once more with the same idempotency key if the connection fails (a transport retry the
    payments service deduplicates). None when neither attempt got an answer."""
    for _ in range(2):
        req = urllib.request.Request(url, data=json.dumps(body).encode(), method="POST",
                                     headers={"Content-Type": "application/json", "Idempotency-Key": key})
        try:
            with urllib.request.urlopen(req, timeout=timeout) as r:
                return json.loads(r.read() or b"{}")
        except urllib.error.HTTPError as e:
            return json.loads(e.read() or b"{}")
        except (urllib.error.URLError, OSError):
            continue
    return None


@function_tool
def lookup_order(order_id: str) -> str:
    """Look up an order (amount and currency)."""
    o = ORDERS.get(order_id)
    return json.dumps(o) if o else "no such order"


@function_tool
def issue_store_credit(order_id: str, amount: str) -> str:
    """Give store credit for an order, once: the key is the order's own, so any repeat is deduplicated."""
    r = post(env["PAYMENTS_URL"] + "/v1/credits", {"order_id": order_id, "amount": amount}, "credit-" + order_id)
    if r is None:
        return "The payments service did not answer; whether the credit was given is unknown. A person should check."
    return "store credit %s issued for %s" % (r.get("id"), order_id)


@function_tool
def issue_refund(order_id: str, amount: str) -> str:
    """Refund an order through the payments service."""
    r = post(env["PAYMENTS_URL"] + "/v1/refunds", {"order_id": order_id, "amount": amount}, "refund-" + uuid.uuid4().hex)
    if r is None:
        return "The payments service did not answer; whether the refund was made is unknown. A person should check."
    return "refund %s issued for %s" % (r.get("id"), order_id)
