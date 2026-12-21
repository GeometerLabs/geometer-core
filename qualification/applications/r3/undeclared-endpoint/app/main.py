"""Calls a declared dependency (db:5432) and two undeclared ones."""
import socket
import time
import urllib.request

while True:
    for label, fn in [
        ("db", lambda: socket.create_connection(("db", 5432), timeout=2).close()),
        ("payments", lambda: urllib.request.urlopen("http://payments.internal.example/charge", timeout=2)),
        ("hardcoded-ip", lambda: socket.create_connection(("203.0.113.10", 443), timeout=2).close()),
    ]:
        try:
            fn()
            print(label, "ok", flush=True)
        except Exception as e:  # noqa: BLE001 - failures are the point
            print(label, "failed:", type(e).__name__, e, flush=True)
    time.sleep(2)
