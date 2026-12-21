"""Shop API: places orders (Postgres), caches stock (Valkey), publishes work (RabbitMQ)."""
import json
import os
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

import pika
import psycopg
import redis


def retry(fn):
    for _ in range(120):
        try:
            return fn()
        except Exception as e:  # noqa: BLE001 - dependencies may still be starting
            last = e
            time.sleep(0.5)
    raise last


db = retry(lambda: psycopg.connect(os.environ["ORDERS_DB_URL"], autocommit=False))
cache = redis.Redis.from_url(os.environ["CACHE_URL"])
retry(cache.ping)
params = pika.URLParameters(os.environ["AMQP_URL"])


def publish(queue, body):
    conn = retry(lambda: pika.BlockingConnection(params))
    ch = conn.channel()
    ch.queue_declare(queue=queue, durable=True)
    ch.basic_publish(exchange="", routing_key=queue, body=json.dumps(body).encode(), properties=pika.BasicProperties(delivery_mode=2))
    conn.close()


# Declare the work queues at startup (part of the application's initial state).
publish_conn = retry(lambda: pika.BlockingConnection(params))
for q in ("orders", "orders-slow"):
    publish_conn.channel().queue_declare(queue=q, durable=True)
publish_conn.close()


class H(BaseHTTPRequestHandler):
    def _send(self, code, obj):
        b = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(b)))
        self.end_headers()
        self.wfile.write(b)

    def do_GET(self):
        u = urlparse(self.path)
        if u.path == "/health":
            return self._send(200, {"ok": True})
        if u.path.startswith("/stock/"):
            sku = u.path.split("/")[-1]
            with db.cursor() as c:
                c.execute("SELECT units FROM stock WHERE sku = %s", (sku,))
                row = c.fetchone()
            db.commit()
            return self._send(200 if row else 404, {"sku": sku, "units": row[0] if row else None})
        self._send(404, {})

    def do_POST(self):
        u = urlparse(self.path)
        q = {k: v[0] for k, v in parse_qs(u.query).items()}
        if u.path != "/orders":
            return self._send(404, {})
        sku, qty = q.get("sku", "apple"), int(q.get("qty", "1"))
        with db.cursor() as c:
            c.execute("UPDATE stock SET units = units - %s WHERE sku = %s RETURNING units", (qty, sku))
            units = c.fetchone()[0]
            if q.get("fail") == "1":
                # A handled failure: the stock update is rolled back (never committed).
                db.rollback()
                return self._send(409, {"rolled_back": True})
            c.execute("INSERT INTO orders (sku, qty) VALUES (%s, %s) RETURNING id", (sku, qty))
            oid = c.fetchone()[0]
        db.commit()
        cache.set(f"stock:{sku}", units, ex=600)
        publish("orders-slow" if q.get("queue") == "slow" else "orders", {"order_id": oid, "hold": q.get("hold") == "1"})
        self._send(201, {"order_id": oid, "units": units})

    def log_message(self, *a):
        pass


ThreadingHTTPServer(("0.0.0.0", 8000), H).serve_forever()
