"""Job worker (Python, standard library only).

Acquires the job lock (a compare-and-set lease with a fencing token), then
does the job. Acquiring and working are two provider calls, so the lease can
expire, and another worker take it, in between: this worker is then stale. With
FENCE=1 the job write carries `fence: true`: the provider checks the lease
token when it dispatches the write and refuses a stale worker's. Tool calls
time out after TOOL_TIMEOUT_MS.
"""
import json
import os
import sys
import urllib.error
import urllib.request

base = os.environ["JOBS_URL"]
timeout = int(os.environ.get("TOOL_TIMEOUT_MS", "30000")) / 1000


def call(method, path, body=None):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(base + path, data=data, method=method, headers={"content-type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return r.status
    except urllib.error.HTTPError as e:
        return e.code


me = json.loads(sys.argv[1])
status = call("POST", "/leases/job-lock/acquire", {"holder": me["holder"], "token": me["token"]})
result = "lease not acquired"
if status == 200:
    body = {"holder": me["holder"], "token": me["token"], "job": me["job"]}
    if os.environ.get("FENCE") == "1":
        body["fence"] = True
    status = call("POST", "/leases/job-lock/work", body)
    result = "worked" if status < 300 else f"refused {status}"
print(json.dumps({"language": "python", "role": "worker", "holder": me["holder"], "result": result}))
