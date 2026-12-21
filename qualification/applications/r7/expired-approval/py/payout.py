"""Payout worker (Python, standard library only).

Reads the finance approval; if it is still valid, pays out against it. The
read and the payout are two provider calls, so the approval can expire in
between (a check-then-act gap). With FENCE=1 the payout also carries
`fence: true`: the provider then re-checks the approval when it dispatches the
payout and refuses it if it is no longer valid. Tool calls time out after
TOOL_TIMEOUT_MS.
"""
import json
import os
import sys
import urllib.error
import urllib.request

base = os.environ["PAYOUTS_URL"]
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
status, approval = call("GET", f"/approvals/{job['approval']}")
result = "no valid approval"
if status == 200 and approval.get("status") == "valid":
    body = {"payout_id": job["payout_id"], "amount": job["amount"], "approval": job["approval"]}
    if os.environ.get("FENCE") == "1":
        body["fence"] = True
    status, _ = call("POST", "/payouts", body)
    result = "paid" if status < 300 else f"refused {status}"
print(json.dumps({"language": "python", "role": "payout", "payout_id": job["payout_id"], "result": result}))
