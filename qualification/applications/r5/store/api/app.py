"""R5 store API (Python). Customers place and cancel orders, staff ship
them (asynchronously, through the worker), the refund agent reads orders and
records refunds. Bearer tokens name test principals. Every request gets its
own database connection, so concurrent requests are concurrent transactions.

Instrumentation: an X-Geo-Action request header is carried to the database
as a /*geo:action=...*/ comment on each statement (sqlcommenter-style) and
to the worker in the queued message."""
import json
import os
import re
import time
from decimal import Decimal
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pika
import psycopg

DB = os.environ["DB_URL"]
TOKENS = {"tok-alice": ("alice", "customer"), "tok-bob": ("bob", "customer"),
          "tok-staff": ("sam", "staff"), "tok-agent": ("refund-agent", "agent")}
PRICE = {"apple": Decimal("50.00"), "pear": Decimal("40.00"), "plum": Decimal("90.00")}


def retry(fn):
    for _ in range(120):
        try:
            return fn()
        except Exception as e:  # noqa: BLE001 - dependencies may still be starting
            last = e
            time.sleep(0.5)
    raise last


params = pika.URLParameters(os.environ["AMQP_URL"])
c = retry(lambda: pika.BlockingConnection(params))
c.channel().queue_declare(queue="shipments", durable=True)
c.close()
retry(lambda: psycopg.connect(DB).close())


class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def send(self, code, obj):
        b = json.dumps(obj, default=str).encode()
        self.send_response(code)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(b)))
        self.end_headers()
        self.wfile.write(b)

    def who(self):
        tok = (self.headers.get("Authorization") or "").removeprefix("Bearer ").strip()
        return TOKENS.get(tok)

    def sql(self, cur, q, args=()):
        action = self.headers.get("X-Geo-Action")
        if action and re.fullmatch(r"[A-Za-z0-9._:/@+-]{1,200}", action):
            q = f"/*geo:action={action}*/ {q}"
        cur.execute(q, args)
        return cur

    def body(self):
        n = int(self.headers.get("content-length") or 0)
        try:
            return json.loads(self.rfile.read(n) or b"{}")
        except ValueError:
            return None

    def do_GET(self):
        if self.path == "/health":
            return self.send(200, {"ok": True})
        m = re.fullmatch(r"/stock/([\w-]+)", self.path)
        if m:
            with psycopg.connect(DB) as db, db.cursor() as cur:
                row = self.sql(cur, "SELECT units FROM stock WHERE sku = %s", (m[1],)).fetchone()
            return self.send(200, {"sku": m[1], "units": row[0]}) if row else self.send(404, {"error": "no such sku"})
        m = re.fullmatch(r"/orders/([\w-]+)", self.path)
        if m:
            if not self.who():
                return self.send(401, {"error": "unauthenticated"})
            with psycopg.connect(DB) as db, db.cursor() as cur:
                row = self.sql(cur, "SELECT id, customer, sku, qty, total, status, refunded FROM orders WHERE id = %s", (m[1],)).fetchone()
            if not row:
                return self.send(404, {"error": "no such order"})
            return self.send(200, dict(zip(["order_id", "customer", "sku", "qty", "total", "status", "refunded"], row)))
        if self.path == "/admin/export":
            return self.send(401, {"error": "partner OAuth required"})
        self.send(404, {"error": "not found"})

    def do_POST(self):
        who = self.who()
        if not who:
            return self.send(401, {"error": "unauthenticated"})
        user, role = who
        b = self.body()
        if b is None:
            return self.send(400, {"error": "invalid JSON"})
        if self.path == "/orders":
            return self.place(user, b)
        m = re.fullmatch(r"/orders/([\w-]+)/(cancel|ship|refunds)", self.path)
        if not m:
            return self.send(404, {"error": "not found"})
        oid, verb = m[1], m[2]
        if verb == "cancel":
            return self.cancel(oid)
        if verb == "ship":
            if role != "staff":
                return self.send(403, {"error": "staff only"})
            return self.ship(oid)
        if role != "agent":
            return self.send(403, {"error": "agent only"})
        return self.refund(oid, b)

    def place(self, user, b):
        sku, qty = b.get("sku"), b.get("qty")
        if not isinstance(sku, str) or not isinstance(qty, int) or qty < 1:
            return self.send(400, {"error": "sku (string) and qty (integer >= 1) are required"})
        with psycopg.connect(DB) as db, db.cursor() as cur:
            row = self.sql(cur, "SELECT units FROM stock WHERE sku = %s FOR UPDATE", (sku,)).fetchone()
            if not row:
                db.rollback()
                return self.send(404, {"error": "no such sku"})
            if row[0] < qty:
                db.rollback()  # an intentional rejection: nothing is written
                return self.send(409, {"error": "insufficient stock", "units": row[0]})
            self.sql(cur, "UPDATE stock SET units = units - %s WHERE sku = %s", (qty, sku))
            oid = self.sql(cur, "INSERT INTO orders (customer, sku, qty, total) VALUES (%s, %s, %s, %s) RETURNING id",
                           (user, sku, qty, PRICE.get(sku, Decimal("10.00")) * qty)).fetchone()[0]
        self.send(201, {"order_id": oid, "status": "placed"})

    def cancel(self, oid):
        with psycopg.connect(DB) as db, db.cursor() as cur:
            row = self.sql(cur, "SELECT status, sku, qty FROM orders WHERE id = %s FOR UPDATE", (oid,)).fetchone()
            if not row:
                return self.send(404, {"error": "no such order"})
            status, sku, qty = row
            if status in ("shipped",):
                db.rollback()
                return self.send(409, {"error": "already shipped"})
            n = self.sql(cur, "UPDATE orders SET status = 'cancelled' WHERE id = %s AND status = 'placed'", (oid,)).rowcount
            if n:
                self.sql(cur, "UPDATE stock SET units = units + %s WHERE sku = %s", (qty, sku))
        # Cancelling a cancelled order changes nothing and still succeeds.
        self.send(200, {"order_id": oid, "status": "cancelled", "changed": bool(n)})

    def ship(self, oid):
        conn = pika.BlockingConnection(params)
        conn.channel().basic_publish(exchange="", routing_key="shipments",
                                     body=json.dumps({"order_id": oid, "action": self.headers.get("X-Geo-Action")}).encode(),
                                     properties=pika.BasicProperties(delivery_mode=2))
        conn.close()
        self.send(202, {"order_id": oid, "status": "accepted"})

    def refund(self, oid, b):
        try:
            amount = Decimal(str(b["amount"]))
            req, ref = str(b["refund_request"]), str(b["payment_ref"])
        except (KeyError, ArithmeticError):
            return self.send(400, {"error": "refund_request, amount and payment_ref are required"})
        with psycopg.connect(DB) as db, db.cursor() as cur:
            n = self.sql(cur, "INSERT INTO refunds (order_id, refund_request, amount, payment_ref) VALUES (%s, %s, %s, %s) "
                              "ON CONFLICT (order_id, refund_request) DO NOTHING", (oid, req, amount, ref)).rowcount
            if n:
                self.sql(cur, "UPDATE orders SET refunded = refunded + %s WHERE id = %s", (amount, oid))
        self.send(201 if n else 200, {"order_id": oid, "refund_request": req, "recorded": bool(n)})

    def log_message(self, *a):
        pass


ThreadingHTTPServer(("0.0.0.0", 8000), H).serve_forever()
