"""Each client calls GET https://api.github.com/repos/acme/shop and prints one JSON line."""
import json, ssl, sys, urllib.request, http.client

URL = "https://api.github.com/repos/acme/shop"
only = sys.argv[1] if len(sys.argv) > 1 else None


def urllib_client():
    with urllib.request.urlopen(URL, timeout=10) as r:
        return {"status": r.status, "body": str(json.load(r))[:60]}


def http_client_strict():
    # Strict X.509 verification (what Python 3.13 turns on by default): needs key identifiers.
    ctx = ssl.create_default_context()
    ctx.verify_flags |= ssl.VERIFY_X509_STRICT
    c = http.client.HTTPSConnection("api.github.com", context=ctx, timeout=10)
    c.request("GET", "/repos/acme/shop")
    r = c.getresponse()
    return {"status": r.status, "body": r.read().decode()[:60]}


def requests_client():
    import requests
    r = requests.get(URL, timeout=10)
    return {"status": r.status_code, "body": r.text[:60]}


def httpx_client():
    import httpx
    r = httpx.get(URL, timeout=10)
    return {"status": r.status_code, "body": r.text[:60]}


def certifi_pinned():
    # A client that trusts only the certifi bundle (it ignores the environment): it must be reported.
    import certifi, requests
    r = requests.get(URL, timeout=10, verify=certifi.where())
    return {"status": r.status_code}


def unknown_host():
    import requests
    return {"status": requests.get("https://evil.example/", timeout=10).status_code}


clients = dict(urllib=urllib_client, http_client_strict=http_client_strict, requests=requests_client,
               httpx=httpx_client, certifi_pinned=certifi_pinned, unknown_host=unknown_host)
for name, f in clients.items():
    if only and only != name:
        continue
    try:
        print(json.dumps({"client": "py:" + name, "ok": True, **f()}), flush=True)
    except Exception as e:  # noqa: BLE001
        print(json.dumps({"client": "py:" + name, "ok": False, "error": type(e).__name__ + ": " + str(e)[:160]}), flush=True)
