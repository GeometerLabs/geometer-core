"""Geometer's stdio MCP bridge (real-agents slice 8, deferred D28).

An MCP host starts a stdio server with a command. In Geometer's sandbox that command is this bridge, followed by
`--` and the project's own command:

    python3 /geo/geo_mcp_bridge.py --name files -- node server.mjs

The bridge starts the real server and relays JSON-RPC lines between the host and it, unchanged, with three
additions that make the server's tools behave like the tools of an HTTP MCP server in the tool world:

1. `tools/list` answers are registered with the tool world (the tools are observed by name).
2. Before a `tools/call` reaches the server, the call is offered to the tool world, which holds it like any
   other tool call and says which alternative to enact: run it; fail it before it reaches the server (a lost
   request: the server never sees it); or run it and withhold the reply (a lost reply: the effect happened,
   the host is told the call timed out).
3. The outcome (returned or raised, a digest and a short preview) is reported after the server answers.

It uses the same tool-world routes as the in-process hooks (ADR-0042): `/__geo/inprocess/hello`,
`/runs/<run>/tools/<name>`, `/__geo/inprocess/outcome`. Without a tool world address (GEO_INPROCESS_URL, or /geo/mcp-bridge.json baked into
the sandbox image) it only relays. It needs nothing beyond the standard library. What the server itself does (files, databases) is not
observed here: a call is "observed, effect unknown" unless a service the tool world answers confirms it.
"""

import hashlib
import json
import os
import re
import subprocess
import sys
import threading
import time
import urllib.request

def _tool_world_url():
    """The tool world's address: the environment, else the file baked into Geometer's image. MCP hosts start a
    stdio server with a scrubbed environment (the official client passes only HOME, PATH and a few more), so the
    variable alone would leave the bridge idle exactly where it is needed."""
    url = os.environ.get("GEO_INPROCESS_URL", "")
    if not url:
        try:
            url = json.load(open(os.environ.get("GEO_MCP_BRIDGE_CONFIG", "/geo/mcp-bridge.json"))).get("url", "")
        except (OSError, ValueError):
            url = ""
    return url.rstrip("/")


URL = _tool_world_url()
TIMEOUT_S = float(os.environ.get("GEO_INPROCESS_TIMEOUT_S", "900"))
TIMEOUT_TEXT = "The request timed out. Please try again."
_opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))


TRUST_VARS = ("NODE_EXTRA_CA_CERTS", "SSL_CERT_FILE", "REQUESTS_CA_BUNDLE", "CURL_CA_BUNDLE", "GIT_SSL_CAINFO", "AWS_CA_BUNDLE", "DENO_CERT")


def child_env():
    """The server's environment. A host that scrubs it drops the variables that make Node and Python trust the test
    certificate of the simulated https providers, so they are put back when the sandbox's certificate is there."""
    env = dict(os.environ)
    ca = os.environ.get("GEO_TLS_CA", "/geo-tls/ca.crt")
    if os.path.exists(ca):
        for v in TRUST_VARS:
            env.setdefault(v, ca)
    return env


def safe_name(name):
    return re.sub(r"[^A-Za-z0-9_.-]", "_", str(name or "tool"))[:80] or "tool"


def _request(path, body, headers=None, timeout=TIMEOUT_S):
    data = json.dumps(body, default=str).encode()
    h = {"Content-Type": "application/json"}
    h.update(headers or {})
    req = urllib.request.Request(URL + path, data=data, method="POST", headers=h)
    with _opener.open(req, timeout=timeout) as r:
        raw = r.read()
        try:
            parsed = json.loads(raw or b"{}")
        except ValueError:
            parsed = {}
        return r.status, {k.lower(): v for k, v in r.headers.items()}, parsed


def installed(package):
    """What the image's build step recorded for a package this server launches (version, integrity), if anything."""
    try:
        for line in open(os.environ.get("GEO_MCP_INSTALLED", "/geo/mcp-installed.json")):
            rec = json.loads(line)
            if rec.get("name") == package or rec.get("spec") == package:
                return rec
    except (OSError, ValueError):
        pass
    return None


def launch_argv(argv, rec):
    """`npx -y <package> args` becomes the installed program run directly when the build step recorded where it is: npx
    cannot resolve a git or URL package offline, and a registry one is then not looked up either."""
    if not rec or not rec.get("bin") or os.path.basename(argv[0]) != "npx":
        return argv
    for i, a in enumerate(argv[1:], 1):
        if a == rec.get("spec") or a == rec.get("name") or a.startswith(str(rec.get("name")) + "@"):
            return ["node", rec["bin"]] + argv[i + 1:]
    return argv


def _preview(text):
    text = text if isinstance(text, str) else json.dumps(text, default=str)
    return text[:300], hashlib.sha256(text.encode()).hexdigest()[:16]


class Bridge:
    def __init__(self, name, argv, send_out=None, package=None):
        self.name = name
        self.package = installed(package) if package else None
        self.argv = launch_argv(argv, self.package)
        self.active = bool(URL)
        self.run = None
        self.pending = {}  # rpc id (json text) -> kind: "list" | {"tool","call","fault","started"}
        self.lock = threading.Lock()
        self.out_lock = threading.Lock()
        self.send_out = send_out or self._stdout

    def _stdout(self, line):
        with self.out_lock:
            sys.stdout.write(line if line.endswith("\n") else line + "\n")
            sys.stdout.flush()

    def say(self, msg):
        sys.stderr.write("geometer mcp bridge: " + msg + "\n")
        sys.stderr.flush()

    # ------------------------------------------------------------------ tool world
    def hello(self, tools):
        if not self.active:
            return
        body = {
            "framework": "mcp-stdio/" + self.name,
            "version": None,
            "tested": False,
            "capture": "bridge",
            "runtime": "python %d.%d" % sys.version_info[:2],
            "observed": [{"tool": safe_name(t.get("name")), "source": "mcp:" + self.name, "capture": "bridge"} for t in tools],
            "not_observed": [],
            "pid": os.getpid(),
        }
        if self.package:
            body["package"] = self.package  # version and hash recorded when the package was installed at build
        try:
            _, _, r = _request("/__geo/inprocess/hello", body, None, 30)
            self.run = r.get("run") or "r0"
        except Exception as e:
            self.active = False
            self.say("the tool world did not answer (%s); tools run unobserved" % e)

    def offer(self, tool, args):
        """Returns (fault, call) or raises when the tool world is gone."""
        if self.run is None:
            self.hello([])
        if not self.active:
            return None, None
        headers = {"x-geo-inprocess-framework": "mcp-stdio/" + self.name, "x-geo-inprocess-source": "mcp:" + self.name}
        try:
            _, h, body = _request("/runs/%s/tools/%s" % (self.run, safe_name(tool)), args, headers)
        except Exception as e:
            return "lost-request", "closed: %s" % e
        return h.get("x-geo-inprocess-fault"), body.get("call")

    def report(self, tool, call, outcome, error, text, fault, started):
        if not self.active or call is None:
            return
        preview, digest = _preview(text) if outcome == "returned" else (None, None)
        body = {
            "run": self.run, "call": call, "tool": tool, "outcome": outcome, "error": error,
            "result_preview": preview, "result_digest": digest, "context": "none", "changed": [],
            "seconds": round(time.time() - started, 3), "source": "mcp:" + self.name, "fault": fault,
        }
        try:
            _request("/__geo/inprocess/outcome", body, None, 30)
        except Exception as e:
            self.say("could not report the outcome of %s: %s" % (tool, e))

    # ------------------------------------------------------------------ the two directions
    def from_host(self, line, child_in):
        """One line from the host. Returns after it was sent on, or answered."""
        try:
            msg = json.loads(line)
        except ValueError:
            child_in.write(line)
            child_in.flush()
            return
        method = msg.get("method") if isinstance(msg, dict) else None
        rid = json.dumps(msg.get("id")) if isinstance(msg, dict) and msg.get("id") is not None else None
        if method == "tools/list" and rid is not None:
            with self.lock:
                self.pending[rid] = "list"
        elif method == "tools/call" and rid is not None:
            self.wait_until(lambda: "list" not in self.pending.values(), 3)  # the list registers the run first
            params = msg.get("params") or {}
            tool = params.get("name") or "tool"
            args = params.get("arguments") if isinstance(params.get("arguments"), dict) else {}
            fault, call = self.offer(tool, args)
            if fault == "lost-request":
                # The server never sees the call; the host is told it timed out.
                self.report(tool, call, "raised", "lost request", None, fault, time.time())
                self.send_out(json.dumps({"jsonrpc": "2.0", "id": msg.get("id"),
                                          "error": {"code": -32001, "message": TIMEOUT_TEXT}}))
                return
            with self.lock:
                self.pending[rid] = {"tool": tool, "call": call, "fault": fault, "started": time.time()}
        child_in.write(line if line.endswith("\n") else line + "\n")
        child_in.flush()

    def wait_until(self, done, seconds):
        end = time.time() + seconds
        while time.time() < end:
            with self.lock:
                if done():
                    return
            time.sleep(0.02)

    def from_server(self, line):
        """One line from the server: relayed, answered differently (a lost reply), or kept for the report."""
        try:
            msg = json.loads(line)
        except ValueError:
            self.send_out(line)
            return
        rid = json.dumps(msg.get("id")) if isinstance(msg, dict) and msg.get("id") is not None and "method" not in msg else None
        with self.lock:
            kind = self.pending.pop(rid, None) if rid is not None else None
        if kind == "list":
            tools = ((msg.get("result") or {}).get("tools")) or []
            if self.run is None or tools:
                self.hello([t for t in tools if isinstance(t, dict)])
        elif isinstance(kind, dict):
            result = msg.get("result")
            is_error = "error" in msg or (isinstance(result, dict) and result.get("isError") is True)
            text = json.dumps(result if result is not None else msg.get("error"), sort_keys=True, default=str)
            self.report(kind["tool"], kind["call"], "raised" if is_error else "returned",
                        text[:300] if is_error else None, text, kind["fault"], kind["started"])
            if kind["fault"] == "lost-reply":
                self.send_out(json.dumps({"jsonrpc": "2.0", "id": msg.get("id"),
                                          "error": {"code": -32001, "message": TIMEOUT_TEXT}}))
                return
        self.send_out(line)

    def fail_pending(self):
        """The server ended with answers still owed (it died on a lost reply, say): the host is told, so it does not wait forever."""
        with self.lock:
            owed = list(self.pending.items())
            self.pending.clear()
        for rid, kind in owed:
            if isinstance(kind, dict):
                self.report(kind["tool"], kind["call"], "raised", "the server stopped", None, kind["fault"], kind["started"])
            self.send_out(json.dumps({"jsonrpc": "2.0", "id": json.loads(rid),
                                      "error": {"code": -32000, "message": "The server stopped before it answered."}}))

    def serve(self, stdin=None):
        child = subprocess.Popen(self.argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1, env=child_env())

        def pump():
            for line in child.stdout:
                self.from_server(line.rstrip("\n"))
            self.fail_pending()

        t = threading.Thread(target=pump, daemon=True)
        t.start()
        try:
            for line in (stdin or sys.stdin):
                if line.strip():
                    self.from_host(line.rstrip("\n"), child.stdin)
        except (BrokenPipeError, ValueError):
            pass
        # The host closed its side: answers still owed to it are relayed before the server is closed.
        self.wait_until(lambda: not self.pending, 10)
        try:
            child.stdin.close()
        except Exception:
            pass
        try:
            child.wait(timeout=10)
        except subprocess.TimeoutExpired:
            child.kill()
        t.join(timeout=2)
        return child.returncode or 0


def main(argv):
    name = "server"
    if "--" not in argv:
        sys.stderr.write("usage: geo_mcp_bridge.py [--name N] [--package P] -- command args...\n")
        return 2
    i = argv.index("--")
    head, cmd = argv[:i], argv[i + 1:]
    if "--name" in head and head.index("--name") + 1 < len(head):
        name = head[head.index("--name") + 1]
    if not cmd:
        return 2
    package = head[head.index("--package") + 1] if "--package" in head and head.index("--package") + 1 < len(head) else None
    return Bridge(name, cmd, package=package).serve()


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
