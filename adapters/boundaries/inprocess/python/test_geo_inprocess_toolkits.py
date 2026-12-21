"""Contract tests of the hook's tool-kit and Temporal parts (the frameworks of `use_framework`), against a fake
tool world on loopback. The Temporal test needs `temporalio` and is skipped without it. No container, no model.

    python -m unittest test_geo_inprocess_toolkits
"""

import asyncio
import http.server
import json
import os
import socket
import sys
import threading
import types
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))


class World(http.server.BaseHTTPRequestHandler):
    calls, outcomes, hellos, directives = [], [], [], []
    order = []  # "call" / "outcome", in the order the world heard them

    def log_message(self, *a):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))) or b"{}")
        extra = {}
        if self.path == "/__geo/inprocess/hello":
            World.hellos.append(body)
            out = {"run": "r1"}
        elif self.path == "/__geo/inprocess/outcome":
            World.order.append("outcome")
            World.outcomes.append(body)
            out = {"ok": True}
        else:
            fault = World.directives.pop(0) if World.directives else None
            World.order.append("call")
            World.calls.append({"path": self.path, "args": body, "fault": fault,
                                "framework": self.headers.get("x-geo-inprocess-framework"),
                                "source": self.headers.get("x-geo-inprocess-source")})
            if fault:
                extra["x-geo-inprocess-fault"] = fault
            out = {"call": "c%d" % len(World.calls)}
        b = json.dumps(out).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(b)))
        for k, v in extra.items():
            self.send_header(k, v)
        self.end_headers()
        self.wfile.write(b)


s = socket.socket()
s.bind(("127.0.0.1", 0))
PORT = s.getsockname()[1]
s.close()
SERVER = http.server.ThreadingHTTPServer(("127.0.0.1", PORT), World)
threading.Thread(target=SERVER.serve_forever, daemon=True).start()
os.environ["GEO_INPROCESS_URL"] = "http://127.0.0.1:%d" % PORT
sys.path.insert(0, HERE)

import geo_inprocess  # noqa: E402


def reset():
    World.calls.clear()
    World.outcomes.clear()
    World.order.clear()
    World.directives.clear()


class ToolKit(unittest.TestCase):
    """A tau-bench style kit: `use_tool(name, **arguments)` dispatches to a method."""

    @classmethod
    def setUpClass(cls):
        mod = types.ModuleType("fakebench.toolkit")

        class ToolKitBase:
            def __init__(self):
                self.refunds = []
                self.tools = {"issue_refund": self.issue_refund, "get_order": self.get_order}

            def use_tool(self, tool_name, **kwargs):
                return self.tools[tool_name](**kwargs)

            def issue_refund(self, order_id, amount):
                self.refunds.append((order_id, amount))
                return "refunded"

            def get_order(self, order_id):
                return {"id": order_id}

        mod.ToolKitBase = ToolKitBase
        pkg = types.ModuleType("fakebench")
        sys.modules.update({"fakebench": pkg, "fakebench.toolkit": mod})
        cls.state = geo_inprocess.install_toolkit("fakebench", "fakebench.toolkit")
        cls.Kit = ToolKitBase
        geo_inprocess.hello_tools({"issue_refund": "tools.py:3"})

    def setUp(self):
        reset()

    def test_a_call_is_offered_then_run_then_reported(self):
        self.assertTrue(self.state["active"], self.state)
        kit = self.Kit()
        self.assertEqual(kit.use_tool("issue_refund", order_id="o1", amount=5), "refunded")
        self.assertEqual(kit.refunds, [("o1", 5)])
        self.assertEqual(World.calls[0]["path"], "/runs/r1/tools/issue_refund")
        self.assertEqual(World.calls[0]["args"], {"order_id": "o1", "amount": 5})
        self.assertTrue(World.calls[0]["framework"].startswith("tool-kit/"))
        self.assertEqual((World.outcomes[0]["tool"], World.outcomes[0]["outcome"]), ("issue_refund", "returned"))
        self.assertEqual(World.hellos[0]["observed"][0]["tool"], "issue_refund")

    def test_a_lost_request_never_runs_the_tool_and_a_lost_reply_runs_it_then_fails(self):
        kit = self.Kit()
        World.directives.extend(["lost-request", "lost-reply"])
        with self.assertRaises(TimeoutError):
            kit.use_tool("issue_refund", order_id="o1", amount=5)
        self.assertEqual(kit.refunds, [])
        with self.assertRaises(TimeoutError):
            kit.use_tool("issue_refund", order_id="o1", amount=5)
        self.assertEqual(kit.refunds, [("o1", 5)])
        self.assertEqual(World.outcomes[-1]["fault"], "lost-reply")

    def test_what_a_call_changed_in_the_kits_database_is_reported_whatever_its_size(self):
        kit = self.Kit()
        kit.db = {"orders": {"o%d" % i: {"refunded": 0} for i in range(500)}, "users": {"u1": {"name": "a"}}}

        def issue(order_id, amount):
            kit.db["orders"][order_id]["refunded"] += amount
            return "refunded"

        kit.tools["issue_refund"] = issue
        kit.use_tool("issue_refund", order_id="o499", amount=5)
        out = World.outcomes[-1]
        self.assertEqual(out["context"], "observed")
        self.assertEqual([c["field"] for c in out["changed"]], ["orders.o499"], "a record past any cap is still seen")
        kit.use_tool("get_order", order_id="o1")
        self.assertEqual(World.outcomes[-1]["changed"], [], "a read changes nothing")

    def test_a_tool_that_raises_is_reported_and_re_raised(self):
        kit = self.Kit()
        with self.assertRaises(KeyError):
            kit.use_tool("missing", x=1)
        self.assertEqual(World.outcomes[-1]["outcome"], "raised")


try:
    import temporalio.worker  # noqa: F401
    import temporalio.activity  # noqa: F401
    HAVE_TEMPORAL = True
except ImportError:
    HAVE_TEMPORAL = False


@unittest.skipUnless(HAVE_TEMPORAL, "temporalio is not installed")
class Temporal(unittest.TestCase):
    def setUp(self):
        reset()

    def test_one_dataclass_argument_stands_for_its_fields_and_positional_ones_are_named(self):
        import dataclasses

        @dataclasses.dataclass
        class Req:
            order_id: str
            amount: int

        def issue(request):
            return None

        def lookup(order_id, depth):
            return None

        self.assertEqual(geo_inprocess._activity_args(issue, [Req("o1", 5)]), {"order_id": "o1", "amount": 5})
        self.assertEqual(geo_inprocess._activity_args(lookup, ["o1", 2]), {"order_id": "o1", "depth": 2})

    def test_the_interceptor_offers_every_attempt_and_fails_it_before_or_after_the_activity(self):
        import temporalio.activity as act
        import temporalio.worker as worker

        geo_inprocess.use_framework("temporal", "temporalio")
        geo_inprocess.hello_tools({"issue_refund": "a.py:1"})
        ran = []

        class Next(worker.ActivityInboundInterceptor):
            def __init__(self):
                pass

            async def execute_activity(self, input):
                ran.append(input.args)
                return "ok"

        info = types.SimpleNamespace(activity_type="issue_refund")
        act.info = lambda: info  # the real one needs a running activity
        inbound = geo_inprocess.temporal_interceptor().intercept_activity(Next())

        def fn(order_id):
            return None

        inp = types.SimpleNamespace(fn=fn, args=["o1"])
        self.assertEqual(asyncio.run(inbound.execute_activity(inp)), "ok")
        self.assertEqual(World.calls[0]["args"], {"order_id": "o1"})
        World.directives.append("lost-request")
        with self.assertRaises(TimeoutError):
            asyncio.run(inbound.execute_activity(inp))
        self.assertEqual(len(ran), 1, "a lost request does not run the activity")
        World.directives.append("lost-reply")
        with self.assertRaises(TimeoutError):
            asyncio.run(inbound.execute_activity(inp))
        self.assertEqual(len(ran), 2, "a lost reply runs it first")


class WaitingWorkflowTests(unittest.TestCase):
    """A workflow that waits for a person: Geometer sends one of its own signals, labelled, with arguments from the
    workflow's queries or its types. A refusal-like handler is never sent."""

    class Flow:
        def customer_answer(self, question_id: str, answer: str) -> None: ...

        def approve(self, note: str = "") -> None: ...

        def release(self) -> None: ...

        def reject(self, reason: str) -> None: ...

        def confirm(self, ok: bool, count: int) -> None: ...

        def stage_progress(self): ...

    HANDLERS = [
        {"kind": "signal", "method": "reject", "name": "reject"},
        {"kind": "signal", "method": "release", "name": "release"},
        {"kind": "signal", "method": "customer_answer", "name": "customer_answer"},
        {"kind": "signal", "method": "confirm", "name": "confirm"},
        {"kind": "query", "method": "stage_progress", "name": "stage_progress"},
    ]

    class Handle:
        def __init__(self, state):
            self.state, self.signals = state, []

        async def query(self, name):
            return self.state

        async def signal(self, name, args=()):
            self.signals.append((name, list(args)))

    def test_arguments_come_from_the_workflows_own_query_then_its_types(self):
        state = {"stage_progress": {"pending_question": {"question_id": "item_opened", "suggested_answer": "Yes"}}}
        args, why = geo_inprocess.handler_arguments(self.Flow.customer_answer, state)
        self.assertEqual(args, ["item_opened", "Yes"])
        self.assertTrue(all("workflow's own" in w for w in why), why)
        args, why = geo_inprocess.handler_arguments(self.Flow.confirm, {})
        self.assertEqual(args, [True, 1])
        self.assertTrue(all("chosen by Geometer" in w for w in why), why)
        # Optional parameters are left out; a handler with none sends nothing.
        self.assertEqual(geo_inprocess.handler_arguments(self.Flow.approve, {})[0], [])

    def test_one_signal_per_call_the_answer_first_and_never_a_refusal(self):
        h = self.Handle({"pending": {"question_id": "damage", "suggested_answer": "Split seam"}})
        sent = []
        names = []
        for _ in range(6):
            c = asyncio.run(geo_inprocess.temporal_unblock(h, self.Flow, self.HANDLERS, sent))
            if c is None:
                break
            names.append(c["name"])
        self.assertEqual(names[0], "customer_answer", "what the workflow's query names comes first")
        self.assertEqual(h.signals[0], ("customer_answer", ["damage", "Split seam"]))
        self.assertIn("release", names)
        self.assertIn("confirm", names)
        self.assertNotIn("reject", names)
        self.assertEqual(len(names), len(set(names)), "the same signal with the same arguments is sent once")

    def test_the_limit_stops_sending(self):
        h = self.Handle({})
        sent = [("x", "[]")] * 8
        self.assertIsNone(asyncio.run(geo_inprocess.temporal_unblock(h, self.Flow, self.HANDLERS, sent)))
        self.assertEqual(h.signals, [])


class WatchRunsTests(unittest.TestCase):
    """Agents built inside functions: the first run registers the process, once, and starts without guardrails."""

    def test_the_first_run_registers_and_strips_guardrails(self):
        agents = types.ModuleType("agents")
        started = []

        class Runner:
            @classmethod
            async def run(cls, starting_agent, input, **kw):
                started.append(starting_agent)
                return "ok"

            @classmethod
            def run_sync(cls, starting_agent, input, **kw):
                started.append(starting_agent)
                return "sync"

        agents.Runner = Runner
        saved = sys.modules.get("agents")
        sys.modules["agents"] = agents
        hellos = []
        orig_hello = geo_inprocess.hello
        geo_inprocess.hello = lambda by: hellos.append(sorted(by)) or {}
        try:
            geo_inprocess.watch_runs()
            a = types.SimpleNamespace(name="Made In A Function", tools=[], handoffs=[], input_guardrails=[1], output_guardrails=[2])
            self.assertEqual(asyncio.run(Runner.run(a, "hi")), "ok")
            self.assertEqual(Runner.run_sync(a, "again"), "sync")
            self.assertEqual(len(started), 2)
            self.assertEqual(hellos, [["Made In A Function"]], "registered once, with the agent's name")
            self.assertEqual((a.input_guardrails, a.output_guardrails), ([], []))
        finally:
            geo_inprocess.hello = orig_hello
            if saved is None:
                sys.modules.pop("agents", None)
            else:
                sys.modules["agents"] = saved


if __name__ == "__main__":
    unittest.main()
