"""Contract tests of Geometer's in-process hook for the OpenAI Agents SDK (ADR-0042), against a fake tool
world on loopback and the SDK's own scripted model (agents.testing.ScriptedModel). No container, no model.

Run with an interpreter that has openai-agents installed (tools/inprocess_shims.py makes one):
    GEO_INPROCESS_URL=http://127.0.0.1:<port> python -m unittest test_geo_inprocess
The fake server is started by the test itself; GEO_INPROCESS_URL is set before the hook is imported.
"""

import asyncio
import http.server
import json
import os
import socket
import sys
import threading
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))


class World(http.server.BaseHTTPRequestHandler):
    """What the controlled gateway and the in-process double answer the hook."""

    calls = []
    outcomes = []
    hellos = []
    directives = []  # the next calls' faults, in order: None, "lost-reply", "lost-request"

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
            World.calls.append({"path": self.path, "args": body, "source": self.headers.get("x-geo-inprocess-source"),
                                "framework": self.headers.get("x-geo-inprocess-framework"), "fault": fault})
            extra = {"x-geo-inprocess-fault": fault} if fault else {}
            return self._json({"geometer_inprocess": "fail_before" if fault == "lost-request" else "run", "call": "c%d" % len(World.calls)}, extra)
        self._json({"error": "no route"}, status=404)

    def _json(self, v, headers=None, status=200):
        b = json.dumps(v).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(b)))
        for k, x in (headers or {}).items():
            self.send_header(k, x)
        self.end_headers()
        self.wfile.write(b)


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


PORT = free_port()
SERVER = http.server.ThreadingHTTPServer(("127.0.0.1", PORT), World)
threading.Thread(target=SERVER.serve_forever, daemon=True).start()
os.environ["GEO_INPROCESS_URL"] = "http://127.0.0.1:%d" % PORT
os.environ["OPENAI_AGENTS_DISABLE_TRACING"] = "1"
os.environ.setdefault("OPENAI_API_KEY", "test-not-a-real-key")
sys.path.insert(0, HERE)

import geo_inprocess  # noqa: E402

STATE = geo_inprocess.install()

import agents  # noqa: E402
import pydantic  # noqa: E402
import agents.testing as T  # noqa: E402


class Ctx(pydantic.BaseModel):
    refunds: list = []
    seat: str | None = None


@agents.function_tool
def issue_refund(ctx: agents.RunContextWrapper[Ctx], order_id: str, amount: int) -> str:
    """Refund an order."""
    ctx.context.refunds.append({"order_id": order_id, "amount": amount})
    return "refunded %s" % order_id


ISSUE_REFUND_LINE = issue_refund.__wrapped__.__code__.co_firstlineno


@agents.function_tool
def set_seat(ctx: agents.RunContextWrapper[Ctx], seat: str) -> str:
    """Change the seat (idempotent: setting the same seat again changes nothing)."""
    ctx.context.seat = seat
    return "seat %s" % seat


def agent_with(steps, tools):
    return agents.Agent(name="support", instructions="help", tools=tools, model=T.ScriptedModel(steps))


def run(agent, ctx):
    return asyncio.run(agents.Runner.run(agent, "please help", context=ctx))


def tool_outputs(model):
    """The function_call_output items the model was sent in its last call (the whole conversation), in order."""
    out = []
    for c in model.calls[-1:]:
        items = c.input if isinstance(c.input, list) else []
        for i in items:
            d = i if isinstance(i, dict) else getattr(i, "model_dump", lambda: {})()
            if d.get("type") == "function_call_output":
                out.append(str(d.get("output")))
    return out


class Hook(unittest.TestCase):
    def setUp(self):
        World.calls.clear()
        World.outcomes.clear()
        World.directives.clear()

    def test_00_installed_exactly_on_the_tested_sdk(self):
        self.assertTrue(STATE["active"], STATE)
        self.assertEqual(STATE["capture"], "exact")
        self.assertIn("issue_refund", STATE["wrapped"])
        self.assertTrue(STATE["wrapped"]["issue_refund"]["source"].endswith("test_geo_inprocess.py:%d" % ISSUE_REFUND_LINE),
                        STATE["wrapped"]["issue_refund"])
        hosted = agents.Agent(name="other", tools=[agents.WebSearchTool()])
        s = geo_inprocess.hello({"support": agent_with([], [issue_refund]), "other": hosted})
        self.assertEqual(s["run"], "r%d" % len(World.hellos))
        h = World.hellos[-1]
        self.assertEqual(h["framework"], "openai-agents")
        self.assertEqual(h["version"], agents.__version__)
        self.assertTrue(any(o["tool"] == "issue_refund" for o in h["observed"]))
        self.assertTrue(any("hosted tool" in n["why"] for n in h["not_observed"]), h["not_observed"])

    def test_10_a_call_is_offered_then_run_and_its_run_context_change_reported(self):
        geo_inprocess.hello({})
        a = agent_with([[T.function_call("issue_refund", {"order_id": "o1", "amount": 5}, call_id="c1")], [T.assistant_message("done")]], [issue_refund])
        ctx = Ctx()
        r = run(a, ctx)
        self.assertEqual(r.final_output, "done")
        self.assertEqual(len(ctx.refunds), 1)
        self.assertEqual(len(World.calls), 1)
        c = World.calls[0]
        self.assertTrue(c["path"].startswith("/runs/r") and c["path"].endswith("/tools/issue_refund"), c)
        self.assertEqual(c["args"], {"order_id": "o1", "amount": 5})
        self.assertTrue(c["source"].endswith(":%d" % ISSUE_REFUND_LINE), c)
        self.assertTrue(c["framework"].startswith("openai-agents/"))
        o = World.outcomes[0]
        self.assertEqual((o["call"], o["outcome"], o["context"]), ("c1", "returned", "observed"))
        self.assertEqual([x["field"] for x in o["changed"]], ["refunds"])
        self.assertEqual(o["result_preview"], "refunded o1")

    def test_20_lost_reply_runs_the_tool_then_takes_the_sdks_error_path_and_a_retry_runs_it_again(self):
        geo_inprocess.hello({})
        World.directives[:] = ["lost-reply", None]
        steps = [[T.function_call("issue_refund", {"order_id": "o1", "amount": 5}, call_id="c1")],
                 [T.function_call("issue_refund", {"order_id": "o1", "amount": 5}, call_id="c2")],
                 [T.assistant_message("done")]]
        a = agent_with(steps, [issue_refund])
        ctx = Ctx()
        run(a, ctx)
        self.assertEqual(len(ctx.refunds), 2, "the effect happened before the reply was lost, and again on the retry")
        outs = tool_outputs(a.model)
        self.assertIn("Please try again", outs[0], outs)
        self.assertEqual(outs[1], "refunded o1")
        self.assertEqual([o["fault"] for o in World.outcomes], ["lost-reply", None])
        self.assertTrue(all(o["changed"] for o in World.outcomes))

    def test_30_lost_request_fails_before_the_tool_runs(self):
        geo_inprocess.hello({})
        World.directives[:] = ["lost-request"]
        a = agent_with([[T.function_call("issue_refund", {"order_id": "o2", "amount": 1}, call_id="c1")], [T.assistant_message("ok")]], [issue_refund])
        ctx = Ctx()
        run(a, ctx)
        self.assertEqual(ctx.refunds, [])
        self.assertEqual(World.outcomes, [], "nothing ran, so nothing is reported as having run")
        self.assertIn("Please try again", tool_outputs(a.model)[0])

    def test_40_an_idempotent_tool_reports_no_change_on_a_repeat(self):
        geo_inprocess.hello({})
        steps = [[T.function_call("set_seat", {"seat": "2A"}, call_id="c1")], [T.function_call("set_seat", {"seat": "2A"}, call_id="c2")], [T.assistant_message("ok")]]
        a = agent_with(steps, [set_seat])
        run(a, Ctx())
        self.assertEqual([len(o["changed"]) for o in World.outcomes], [1, 0])

    def test_50_a_raising_tool_is_reported_and_the_sdk_handles_it(self):
        geo_inprocess.hello({})

        @agents.function_tool
        def broken(order_id: str) -> str:
            """Always fails."""
            raise ValueError("no such order")

        a = agent_with([[T.function_call("broken", {"order_id": "x"}, call_id="c1")], [T.assistant_message("ok")]], [broken])
        run(a, Ctx())
        self.assertEqual(World.outcomes[0]["outcome"], "raised")
        self.assertIn("no such order", World.outcomes[0]["error"])


class Versions(unittest.TestCase):
    """An SDK the hook does not recognise is refused with the reason; another shape is wrapped approximately."""

    def _install_with(self, module):
        saved = dict(geo_inprocess.state)
        real = geo_inprocess.importlib.import_module
        geo_inprocess.importlib.import_module = lambda name: module if name == "agents.tool" else real(name)
        try:
            geo_inprocess.state.update(active=False, capture=None, reason=None, version=None)
            return dict(geo_inprocess.install())
        finally:
            geo_inprocess.importlib.import_module = real
            geo_inprocess.state.clear()
            geo_inprocess.state.update(saved)

    def test_60_a_version_without_the_seam_is_refused_with_the_reason(self):
        import dataclasses
        import types as t

        @dataclasses.dataclass
        class FunctionTool:
            name: str = "x"

        s = self._install_with(t.SimpleNamespace(FunctionTool=FunctionTool))
        self.assertFalse(s["active"])
        self.assertIn("cannot be wrapped", s["reason"])

    def test_61_another_invoker_shape_is_wrapped_approximately(self):
        import dataclasses
        import types as t

        @dataclasses.dataclass
        class FunctionTool:
            name: str = "x"
            on_invoke_tool: object = None

        s = self._install_with(t.SimpleNamespace(FunctionTool=FunctionTool))
        self.assertTrue(s["active"])
        self.assertEqual(s["capture"], "approximate")


if __name__ == "__main__":
    unittest.main()
