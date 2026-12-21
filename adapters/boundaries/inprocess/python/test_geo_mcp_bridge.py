"""Contract tests of the stdio MCP bridge against a fake tool world on loopback and a tiny stdio MCP server.
No container, no network beyond loopback.  Run: python3 -m unittest test_geo_mcp_bridge  (in this directory)."""

import http.server
import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))

SERVER = r'''
import json, sys
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m:
        continue
    if m["method"] == "initialize":
        r = {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}}, "serverInfo": {"name": "tiny", "version": "1"}}
    elif m["method"] == "tools/list":
        r = {"tools": [{"name": "issue_refund", "inputSchema": {"type": "object"}}]}
    elif m["method"] == "tools/call":
        open(sys.argv[1], "a").write(json.dumps(m["params"]) + "\n")
        r = {"content": [{"type": "text", "text": "ok"}], "isError": False}
    else:
        r = {}
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
'''


class World(http.server.BaseHTTPRequestHandler):
    calls, outcomes, hellos, directives = [], [], [], []

    def log_message(self, *a):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))) or b"{}")
        if self.path == "/__geo/inprocess/hello":
            World.hellos.append(body)
            return self._json({"run": "r%d" % len(World.hellos)})
        if self.path == "/__geo/inprocess/outcome":
            World.outcomes.append(body)
            return self._json({"ok": True})
        if self.path.startswith("/runs/"):
            fault = World.directives.pop(0) if World.directives else None
            World.calls.append({"path": self.path, "args": body, "fault": fault})
            extra = {"x-geo-inprocess-fault": fault} if fault else {}
            return self._json({"geometer_inprocess": "run", "call": "c%d" % len(World.calls)}, extra)
        self._json({"error": "no route"}, 404)

    def _json(self, v, headers=None, status=200):
        b = json.dumps(v).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(b)))
        for k, x in (headers or {}).items():
            self.send_header(k, x)
        self.end_headers()
        self.wfile.write(b)


def rpc(i, method, params=None):
    return json.dumps({"jsonrpc": "2.0", "id": i, "method": method, "params": params or {}})


class BridgeTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        s = socket.socket()
        s.bind(("127.0.0.1", 0))
        cls.port = s.getsockname()[1]
        s.close()
        cls.httpd = http.server.ThreadingHTTPServer(("127.0.0.1", cls.port), World)
        threading.Thread(target=cls.httpd.serve_forever, daemon=True).start()
        cls.dir = tempfile.mkdtemp()
        cls.server = os.path.join(cls.dir, "server.py")
        open(cls.server, "w").write(SERVER)

    @classmethod
    def tearDownClass(cls):
        cls.httpd.shutdown()

    def setUp(self):
        World.calls, World.outcomes, World.hellos, World.directives = [], [], [], []
        self.log = os.path.join(self.dir, "calls.log")
        if os.path.exists(self.log):
            os.remove(self.log)

    def run_bridge(self, lines, url=True, package=None):
        env = dict(os.environ)
        if package:
            rec = os.path.join(self.dir, "installed.json")
            open(rec, "w").write(json.dumps({"manager": "npm", "name": package, "version": "1.2.3", "integrity": "sha512-abc"}) + "\n")
            env["GEO_MCP_INSTALLED"] = rec
        env.pop("GEO_INPROCESS_URL", None)
        if url:
            env["GEO_INPROCESS_URL"] = "http://127.0.0.1:%d" % self.port
        p = subprocess.run(
            [sys.executable, os.path.join(HERE, "geo_mcp_bridge.py"), "--name", "tiny"] + (["--package", package] if package else []) + ["--", sys.executable, self.server, self.log],
            input="\n".join(lines) + "\n", capture_output=True, text=True, env=env, timeout=60,
        )
        return [json.loads(x) for x in p.stdout.splitlines() if x.strip()]

    def reached_server(self):
        return [json.loads(x) for x in open(self.log).read().splitlines()] if os.path.exists(self.log) else []

    def test_lists_are_registered_and_calls_are_offered_then_reported_in_order(self):
        out = self.run_bridge([rpc(1, "initialize"), rpc(2, "tools/list"), rpc(3, "tools/call", {"name": "issue_refund", "arguments": {"order_id": "o1"}})])
        self.assertEqual([m["id"] for m in out], [1, 2, 3])
        self.assertEqual(out[2]["result"]["content"][0]["text"], "ok")
        self.assertEqual(World.hellos[0]["observed"][0]["tool"], "issue_refund")
        self.assertEqual(World.hellos[0]["framework"], "mcp-stdio/tiny")
        self.assertEqual(World.calls[0]["path"], "/runs/r1/tools/issue_refund")
        self.assertEqual(World.calls[0]["args"], {"order_id": "o1"})
        self.assertEqual(World.outcomes[0]["outcome"], "returned")
        self.assertEqual(self.reached_server()[0]["arguments"], {"order_id": "o1"})

    def test_a_lost_request_never_reaches_the_server(self):
        World.directives = ["lost-request"]
        out = self.run_bridge([rpc(1, "initialize"), rpc(2, "tools/list"), rpc(3, "tools/call", {"name": "issue_refund", "arguments": {}})])
        self.assertEqual(out[2]["error"]["message"], "The request timed out. Please try again.")
        self.assertEqual(self.reached_server(), [])
        self.assertEqual(World.outcomes[0]["fault"], "lost-request")

    def test_a_lost_reply_runs_the_call_and_withholds_the_answer(self):
        World.directives = ["lost-reply"]
        out = self.run_bridge([rpc(1, "initialize"), rpc(2, "tools/list"), rpc(3, "tools/call", {"name": "issue_refund", "arguments": {"order_id": "o2"}})])
        self.assertEqual(len(self.reached_server()), 1)
        self.assertIn("error", out[2])
        self.assertNotIn("result", out[2])
        self.assertEqual(World.outcomes[0]["outcome"], "returned")
        self.assertEqual(World.outcomes[0]["fault"], "lost-reply")

    def test_an_installed_packages_version_and_hash_are_reported_with_the_run(self):
        self.run_bridge([rpc(1, "initialize"), rpc(2, "tools/list")], package="tiny-mcp")
        self.assertEqual(World.hellos[0]["package"]["version"], "1.2.3")
        self.assertEqual(World.hellos[0]["package"]["integrity"], "sha512-abc")

    def test_a_scrubbed_environment_still_finds_the_tool_world_in_the_baked_file(self):
        cfg = os.path.join(self.dir, "bridge.json")
        open(cfg, "w").write(json.dumps({"url": "http://127.0.0.1:%d" % self.port}))
        env = {k: v for k, v in os.environ.items() if k != "GEO_INPROCESS_URL"}
        env["GEO_MCP_BRIDGE_CONFIG"] = cfg
        subprocess.run(
            [sys.executable, os.path.join(HERE, "geo_mcp_bridge.py"), "--name", "tiny", "--", sys.executable, self.server, self.log],
            input="\n".join([rpc(1, "initialize"), rpc(2, "tools/list")]) + "\n", capture_output=True, text=True, env=env, timeout=60,
        )
        self.assertEqual(World.hellos[0]["framework"], "mcp-stdio/tiny")

    def test_a_server_that_dies_on_a_call_does_not_leave_the_host_waiting(self):
        dying = os.path.join(self.dir, "dying.py")
        open(dying, "w").write(SERVER.replace('open(sys.argv[1], "a").write(json.dumps(m["params"]) + "\\n")', "sys.exit(3)"))
        p = subprocess.run(
            [sys.executable, os.path.join(HERE, "geo_mcp_bridge.py"), "--name", "tiny", "--", sys.executable, dying, self.log],
            input="\n".join([rpc(1, "initialize"), rpc(2, "tools/list"), rpc(3, "tools/call", {"name": "issue_refund", "arguments": {}})]) + "\n",
            capture_output=True, text=True, timeout=60, env={**os.environ, "GEO_INPROCESS_URL": "http://127.0.0.1:%d" % self.port},
        )
        out = [json.loads(x) for x in p.stdout.splitlines() if x.strip()]
        self.assertEqual([m["id"] for m in out], [1, 2, 3])
        self.assertEqual(out[2]["error"]["message"], "The server stopped before it answered.")
        self.assertEqual(World.outcomes[0]["outcome"], "raised")

    def test_the_sandbox_certificate_is_trusted_by_the_server_even_when_the_host_scrubbed_the_environment(self):
        sys.path.insert(0, HERE)
        import geo_mcp_bridge
        ca = os.path.join(self.dir, "ca.crt")
        open(ca, "w").write("x")
        os.environ["GEO_TLS_CA"] = ca
        os.environ.pop("NODE_EXTRA_CA_CERTS", None)
        try:
            self.assertEqual(geo_mcp_bridge.child_env()["NODE_EXTRA_CA_CERTS"], ca)
            os.environ["NODE_EXTRA_CA_CERTS"] = "/mine"
            self.assertEqual(geo_mcp_bridge.child_env()["NODE_EXTRA_CA_CERTS"], "/mine")
        finally:
            os.environ.pop("GEO_TLS_CA", None)
            os.environ.pop("NODE_EXTRA_CA_CERTS", None)

    def test_an_installed_package_is_run_directly_and_found_by_its_git_spec(self):
        sys.path.insert(0, HERE)
        import geo_mcp_bridge
        rec = {"name": "mcp-thing", "spec": "github:o/mcp-thing#abc1234", "bin": "/usr/lib/node_modules/mcp-thing/dist/i.js"}
        self.assertEqual(geo_mcp_bridge.launch_argv(["npx", "-y", "github:o/mcp-thing#abc1234", "--x"], rec),
                         ["node", rec["bin"], "--x"])
        self.assertEqual(geo_mcp_bridge.launch_argv(["npx", "-y", "mcp-thing@1.0.0", "a"], rec), ["node", rec["bin"], "a"])
        self.assertEqual(geo_mcp_bridge.launch_argv(["node", "s.js"], rec), ["node", "s.js"])
        self.assertEqual(geo_mcp_bridge.launch_argv(["npx", "other"], rec), ["npx", "other"])
        installed = os.path.join(self.dir, "inst2.json")
        open(installed, "w").write(json.dumps(rec) + "\n")
        os.environ["GEO_MCP_INSTALLED"] = installed
        try:
            self.assertEqual(geo_mcp_bridge.installed("github:o/mcp-thing#abc1234")["name"], "mcp-thing")
        finally:
            os.environ.pop("GEO_MCP_INSTALLED", None)

    def test_without_a_tool_world_it_only_relays(self):
        out = self.run_bridge([rpc(1, "initialize"), rpc(2, "tools/list"), rpc(3, "tools/call", {"name": "issue_refund", "arguments": {}})], url=False)
        self.assertEqual([m["id"] for m in out], [1, 2, 3])
        self.assertEqual(World.calls, [])
        self.assertEqual(len(self.reached_server()), 1)


if __name__ == "__main__":
    unittest.main()
