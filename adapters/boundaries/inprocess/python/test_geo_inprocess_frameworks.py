"""Contract tests of the hook's parts for LangGraph / LangChain, Pydantic AI, CrewAI, Strands and the other Python agent
frameworks, against the fake tool world of `test_geo_inprocess_toolkits` on loopback. Each framework's tests are skipped
when its package is not installed. No container, no model.

    python -m unittest test_geo_inprocess_frameworks
"""

import asyncio
import importlib.util
import unittest

from test_geo_inprocess_toolkits import World, geo_inprocess, reset

g = geo_inprocess


def has(mod):
    try:
        return importlib.util.find_spec(mod) is not None
    except Exception:
        return False


def offered():
    return [c["path"].rsplit("/", 1)[1] for c in World.calls]


class Base(unittest.TestCase):
    def setUp(self):
        reset()

    def lost_request_and_reply(self, call, effects):
        """`call()` runs one tool call. A lost request must not run the tool; a lost reply must run it and then fail."""
        World.directives.extend(["lost-request"])
        before = len(effects)
        with self.assertRaises(Exception):
            call()
        self.assertEqual(len(effects), before, "a lost request never reaches the tool")
        World.directives.extend(["lost-reply"])
        with self.assertRaises(Exception):
            call()
        self.assertEqual(len(effects), before + 1, "a lost reply runs the tool, then fails")
        self.assertEqual(World.outcomes[-1]["fault"], "lost-reply")


@unittest.skipUnless(has("langchain_core"), "langchain-core is not installed")
class LangChain(Base):
    @classmethod
    def setUpClass(cls):
        cls.state = g.install_langchain()
        g.hello_tools({"refund": "agent.py:3", "lookup": "agent.py:9"})

    def test_sync_and_async_tools_are_offered_once_and_reported(self):
        from langchain_core.tools import StructuredTool, tool

        effects = []

        @tool
        def refund(order_id: str, amount: int) -> str:
            """Refund an order."""
            effects.append(order_id)
            return "ok"

        async def lookup_impl(order_id: str) -> str:
            return "found " + order_id

        lookup = StructuredTool.from_function(coroutine=lookup_impl, name="lookup", description="Look up an order.")
        self.assertTrue(self.state["active"], self.state)
        self.assertEqual(refund.invoke({"order_id": "o1", "amount": 5}), "ok")
        self.assertEqual(asyncio.run(refund.ainvoke({"order_id": "o2", "amount": 6})), "ok")
        self.assertEqual(asyncio.run(lookup.ainvoke({"order_id": "o3"})), "found o3")
        self.assertEqual(offered(), ["refund", "refund", "lookup"], "a sync tool run by ainvoke is offered once, not twice")
        self.assertEqual(World.calls[0]["args"], {"order_id": "o1", "amount": 5})
        self.assertTrue(World.calls[0]["framework"].startswith("langgraph/"))
        self.assertIn("test_geo_inprocess_frameworks.py:", World.calls[0]["source"], "the tool function's own file and line")
        self.assertEqual([o["outcome"] for o in World.outcomes], ["returned"] * 3)
        self.assertEqual(effects, ["o1", "o2"])

    def test_a_lost_request_and_a_lost_reply_raise_inside_the_tool_so_its_own_policy_applies(self):
        from langchain_core.tools import tool

        effects = []

        @tool
        def refund(order_id: str, amount: int) -> str:
            """Refund an order."""
            effects.append(order_id)
            return "ok"

        self.lost_request_and_reply(lambda: refund.invoke({"order_id": "o1", "amount": 5}), effects)
        refund.handle_tool_error = True  # the project's own policy turns a tool's ToolException into text; others raise
        World.directives.append("lost-request")
        with self.assertRaises(TimeoutError):
            refund.invoke({"order_id": "o1", "amount": 5})

    def test_a_tool_class_defined_after_the_hook_is_hooked_and_a_tool_node_runs_through_it(self):
        from langchain_core.messages import AIMessage
        from langchain_core.tools import BaseTool

        class Cancel(BaseTool):
            name: str = "cancel"
            description: str = "Cancel."

            def _run(self, booking: str) -> str:
                return "cancelled " + booking

        prebuilt = importlib.import_module("langgraph.prebuilt")
        graph_mod = importlib.import_module("langgraph.graph")
        builder = graph_mod.StateGraph(graph_mod.MessagesState)
        builder.add_node("tools", prebuilt.ToolNode([Cancel()]))
        builder.add_edge(graph_mod.START, "tools")
        node = builder.compile()
        msg = AIMessage(content="", tool_calls=[{"name": "cancel", "args": {"booking": "b1"}, "id": "t1", "type": "tool_call"}])
        out = node.invoke({"messages": [msg]})
        self.assertIn("cancelled b1", out["messages"][-1].content)
        self.assertEqual(offered(), ["cancel"])

    @unittest.skipUnless(has("langchain"), "langchain is not installed")
    def test_a_plain_langchain_agent_is_covered_by_the_same_hook(self):
        agents = importlib.import_module("langchain.agents")
        fakes = importlib.import_module("langchain_core.language_models.fake_chat_models")
        messages = importlib.import_module("langchain_core.messages")
        tools = importlib.import_module("langchain_core.tools")

        class Model(fakes.GenericFakeChatModel):
            def bind_tools(self, tools, **kwargs):
                return self

        @tools.tool
        def refund(order_id: str) -> str:
            """Refund an order."""
            return "ok"

        call = {"name": "refund", "args": {"order_id": "o1"}, "id": "t1", "type": "tool_call"}
        model = Model(messages=iter([messages.AIMessage(content="", tool_calls=[call]), messages.AIMessage(content="done")]))
        agents.create_agent(model, tools=[refund]).invoke({"messages": [("user", "refund")]})
        self.assertEqual(offered(), ["refund"])

    def test_parallel_calls_on_two_event_loops_in_a_row_do_not_fail(self):
        from langchain_core.tools import tool

        @tool
        async def ping(n: int) -> str:
            """Ping."""
            await asyncio.sleep(0.01)
            return str(n)

        async def burst():
            return await asyncio.gather(*[ping.ainvoke({"n": i}) for i in range(4)])

        for _ in range(2):
            self.assertEqual(asyncio.run(burst()), ["0", "1", "2", "3"])
        self.assertEqual(len(World.calls), 8)


@unittest.skipUnless(has("pydantic_ai"), "pydantic-ai is not installed")
class PydanticAi(Base):
    @classmethod
    def setUpClass(cls):
        cls.state = g.install_pydantic_ai()
        g.hello_tools({"refund": "desk.py:5"})
        cls.effects = []

    def agent(self):
        pai = importlib.import_module("pydantic_ai")
        models = importlib.import_module("pydantic_ai.models.test")
        agent = pai.Agent(models.TestModel(call_tools=["refund"]), system_prompt="refund desk")
        effects = self.effects

        @agent.tool_plain
        def refund(order_id: str, amount: int) -> str:
            effects.append(order_id)
            return "ok"

        return agent

    def test_a_function_tool_is_offered_run_and_reported(self):
        self.assertTrue(self.state["active"], self.state)
        self.agent().run_sync("refund o1")
        self.assertEqual(offered(), ["refund"])
        self.assertEqual(set(World.calls[0]["args"]), {"order_id", "amount"})
        self.assertTrue(World.calls[0]["framework"].startswith("pydantic-ai/"))
        self.assertEqual(World.calls[0]["source"], "desk.py:5")
        self.assertEqual(World.outcomes[0]["outcome"], "returned")

    def test_a_lost_request_never_runs_the_tool_and_a_lost_reply_runs_it_then_fails(self):
        self.effects.clear()
        self.lost_request_and_reply(lambda: self.agent().run_sync("refund o1"), self.effects)

    def test_the_async_path_on_two_loops_in_a_row(self):
        for _ in range(2):
            asyncio.run(self.agent().run("refund"))
        self.assertEqual(offered(), ["refund", "refund"])


@unittest.skipUnless(has("crewai"), "crewai is not installed")
class CrewAi(Base):
    @classmethod
    def setUpClass(cls):
        cls.state = g.install_crewai()
        g.hello_tools({"refund": "desk.py:5"})

    def tools(self, effects):
        tools = importlib.import_module("crewai.tools")

        class Refund(tools.BaseTool):
            name: str = "refund"
            description: str = "Refund an order."

            def _run(self, order_id: str) -> str:
                effects.append(order_id)
                return "ok"

        @tools.tool("cancel")
        def cancel(booking: str) -> str:
            """Cancel a booking."""
            effects.append(booking)
            return "cancelled"

        class Ping(tools.BaseTool):
            name: str = "ping"
            description: str = "Ping."

            def _run(self, n: int) -> str:
                return str(n)

            async def _arun(self, n: int) -> str:
                return str(n)

        self.ping = Ping()
        return Refund(), cancel

    def test_both_tool_paths_are_offered_once(self):
        effects = []
        refund, cancel = self.tools(effects)
        self.assertTrue(self.state["active"], self.state)
        self.assertEqual(refund.run(order_id="o1"), "ok")  # the native function-calling path
        self.assertEqual(refund.to_structured_tool().invoke({"order_id": "o2"}), "ok")  # the text path
        self.assertEqual(cancel.run(booking="b1"), "cancelled")  # a `@tool` function runs its function directly
        self.assertEqual(asyncio.run(self.ping.arun(n=3)), "3")
        self.assertEqual(offered(), ["refund", "refund", "cancel", "ping"])
        self.assertEqual(World.calls[0]["args"], {"order_id": "o1"})
        self.assertTrue(World.calls[0]["framework"].startswith("crewai/"))
        self.assertEqual(effects, ["o1", "o2", "b1"])

    def test_a_lost_request_never_runs_the_tool_and_a_lost_reply_runs_it_then_fails(self):
        effects = []
        refund, _ = self.tools(effects)
        self.lost_request_and_reply(lambda: refund.run(order_id="o1"), effects)


@unittest.skipUnless(has("strands"), "strands-agents is not installed")
class Strands(Base):
    @classmethod
    def setUpClass(cls):
        cls.state = g.install_strands()
        g.hello_tools({"refund": "desk.py:5"})

    def agent(self, effects, calls=2):
        strands = importlib.import_module("strands")
        models = importlib.import_module("strands.models")

        class Scripted(models.Model):
            """Asks for `refund` in each of `calls` parallel tool uses, then answers."""

            def __init__(self):
                self.turn = 0

            def update_config(self, **kw):
                pass

            def get_config(self):
                return {}

            async def structured_output(self, *a, **k):
                raise NotImplementedError
                yield

            async def stream(self, messages, tool_specs=None, system_prompt=None, **kw):
                self.turn += 1
                yield {"messageStart": {"role": "assistant"}}
                if self.turn == 1:
                    for i in range(calls):
                        yield {"contentBlockStart": {"start": {"toolUse": {"toolUseId": "t%d" % i, "name": "refund"}}, "contentBlockIndex": i}}
                        yield {"contentBlockDelta": {"delta": {"toolUse": {"input": '{"order_id": "o%d"}' % i}}, "contentBlockIndex": i}}
                        yield {"contentBlockStop": {"contentBlockIndex": i}}
                    yield {"messageStop": {"stopReason": "tool_use"}}
                else:
                    yield {"contentBlockStart": {"start": {}, "contentBlockIndex": 0}}
                    yield {"contentBlockDelta": {"delta": {"text": "done"}, "contentBlockIndex": 0}}
                    yield {"contentBlockStop": {"contentBlockIndex": 0}}
                    yield {"messageStop": {"stopReason": "end_turn"}}
                yield {"metadata": {"usage": {"inputTokens": 0, "outputTokens": 0, "totalTokens": 0}, "metrics": {"latencyMs": 0}}}

        @strands.tool
        def refund(order_id: str) -> str:
            """Refund an order."""
            effects.append(order_id)
            return "ok"

        return strands.Agent(model=Scripted(), tools=[refund], callback_handler=None)

    def test_parallel_tool_uses_are_each_offered_and_reported_on_every_run(self):
        effects = []
        self.assertTrue(self.state["active"], self.state)
        for _ in range(2):
            self.agent(effects)("refund both")
        self.assertEqual(offered(), ["refund"] * 4)
        self.assertEqual(World.order, ["call", "outcome"] * 4, "parallel tool uses are let through one at a time")
        self.assertEqual(sorted(effects), ["o0", "o0", "o1", "o1"])
        self.assertTrue(World.calls[0]["framework"].startswith("strands/"))
        self.assertEqual([o["outcome"] for o in World.outcomes], ["returned"] * 4)

    def test_a_lost_request_cancels_the_tool_and_a_lost_reply_replaces_its_result(self):
        effects = []
        World.directives.append("lost-request")
        result = self.agent(effects, calls=1)("refund")
        self.assertEqual(effects, [], "a lost request never reaches the tool")
        self.assertEqual(str(result), "done\n")
        World.directives.append("lost-reply")
        self.agent(effects, calls=1)("refund")
        self.assertEqual(effects, ["o0"], "a lost reply runs the tool")
        self.assertEqual(World.outcomes[-1]["fault"], "lost-reply")


class MethodHook(Base):
    """What every method-level hook shares: a call is offered once, a lost request never runs the tool, a lost reply runs
    it and then fails. Subclasses build one tool whose body appends to `effects` and call it."""

    install = None
    framework = None

    @classmethod
    def setUpClass(cls):
        if cls.install is None:
            raise unittest.SkipTest("the shared checks")
        cls.state = getattr(g, cls.install)()
        g.hello_tools({"refund": "desk.py:5"})

    def make(self, effects):
        raise NotImplementedError

    def call(self, tool):
        raise NotImplementedError

    def test_a_call_is_offered_with_its_arguments_and_reported(self):
        effects = []
        tool = self.make(effects)
        self.assertTrue(self.state["active"], self.state)
        self.call(tool)
        self.assertEqual(offered(), ["refund"])
        self.assertEqual(World.calls[0]["args"].get("order_id"), "o1")
        self.assertTrue(World.calls[0]["framework"].startswith(self.framework + "/"), World.calls[0]["framework"])
        self.assertEqual((World.outcomes[0]["tool"], World.outcomes[0]["outcome"]), ("refund", "returned"))
        self.assertEqual(effects, ["o1"])

    def test_a_lost_request_never_runs_the_tool_and_a_lost_reply_runs_it_then_fails(self):
        effects = []
        tool = self.make(effects)
        self.lost_request_and_reply(lambda: self.call(tool), effects)


@unittest.skipUnless(has("llama_index.core"), "llama-index-core is not installed")
class LlamaIndex(MethodHook):
    install, framework = "install_llamaindex", "llamaindex"

    def make(self, effects):
        tools = importlib.import_module("llama_index.core.tools")

        def refund(order_id: str) -> str:
            """Refund an order."""
            effects.append(order_id)
            return "ok"

        return tools.FunctionTool.from_defaults(fn=refund)

    def call(self, tool):
        return asyncio.run(tool.acall(order_id="o1")) if World.calls and len(World.calls) % 2 else tool.call(order_id="o1")


@unittest.skipUnless(has("smolagents"), "smolagents is not installed")
class Smolagents(MethodHook):
    install, framework = "install_smolagents", "smolagents"

    def make(self, effects):
        sm = importlib.import_module("smolagents")

        @sm.tool
        def refund(order_id: str) -> str:
            """Refund an order.

            Args:
                order_id: the order
            """
            effects.append(order_id)
            return "ok"

        return refund

    def call(self, tool):
        return tool(order_id="o1")


@unittest.skipUnless(has("haystack"), "haystack-ai is not installed")
class Haystack(MethodHook):
    install, framework = "install_haystack", "haystack"

    def make(self, effects):
        tools = importlib.import_module("haystack.tools")

        def refund(order_id: str) -> str:
            effects.append(order_id)
            return "ok"

        return tools.Tool(name="refund", description="Refund.", parameters={"type": "object", "properties": {"order_id": {"type": "string"}}}, function=refund)

    def call(self, tool):
        return tool.invoke(order_id="o1")


@unittest.skipUnless(has("autogen_core"), "autogen-core is not installed")
class AutoGen(MethodHook):
    install, framework = "install_autogen", "autogen"

    def make(self, effects):
        tools = importlib.import_module("autogen_core.tools")

        def refund(order_id: str) -> str:
            effects.append(order_id)
            return "ok"

        return tools.FunctionTool(refund, description="Refund.", name="refund")

    def call(self, tool):
        core = importlib.import_module("autogen_core")
        return asyncio.run(tool.run_json({"order_id": "o1"}, core.CancellationToken()))


@unittest.skipUnless(has("agent_framework"), "agent-framework is not installed")
class AgentFramework(MethodHook):
    install, framework = "install_agent_framework", "agent-framework"

    def make(self, effects):
        af = importlib.import_module("agent_framework")

        @af.tool(name="refund", approval_mode="never_require")
        def refund(order_id: str) -> str:
            """Refund an order."""
            effects.append(order_id)
            return "ok"

        return refund

    def call(self, tool):
        return asyncio.run(tool.invoke(arguments={"order_id": "o1"}))


@unittest.skipUnless(has("agno"), "agno is not installed")
class Agno(MethodHook):
    install, framework = "install_agno", "agno"

    def make(self, effects):
        fn = importlib.import_module("agno.tools.function")

        def refund(order_id: str) -> str:
            """Refund an order."""
            effects.append(order_id)
            return "ok"

        return fn.FunctionCall(function=fn.Function.from_callable(refund), arguments={"order_id": "o1"})

    def call(self, tool):
        result = tool.execute()
        if result.status != "success":
            raise RuntimeError(result.error)  # Agno reports a failed tool as a result, which the model reads
        return result

    def test_the_synthetic_failure_is_agnos_own_failed_result(self):
        effects = []
        World.directives.append("lost-request")
        result = self.make(effects).execute()
        self.assertEqual((result.status, effects), ("failure", []))


@unittest.skipUnless(has("claude_agent_sdk"), "claude-agent-sdk is not installed")
class ClaudeAgentSdk(MethodHook):
    install, framework = "install_claude_agent_sdk", "claude-agent-sdk"

    def make(self, effects):
        sdk = importlib.import_module("claude_agent_sdk")

        @sdk.tool("refund", "Refund an order.", {"order_id": str})
        async def refund(args):
            effects.append(args["order_id"])
            return {"content": [{"type": "text", "text": "ok"}]}

        return refund

    def call(self, tool):
        return asyncio.run(tool.handler({"order_id": "o1"}))


@unittest.skipUnless(has("google.adk"), "google-adk is not installed")
class GoogleAdk(Base):
    @classmethod
    def setUpClass(cls):
        cls.state = g.install_google_adk()
        g.hello_tools({"refund": "desk.py:5"})

    def run_agent(self, effects):
        models = importlib.import_module("google.adk.models.base_llm")
        resp = importlib.import_module("google.adk.models.llm_response")
        agents = importlib.import_module("google.adk.agents")
        runners = importlib.import_module("google.adk.runners")
        types = importlib.import_module("google.genai.types")

        class Scripted(models.BaseLlm):
            model: str = "scripted"

            async def generate_content_async(self, llm_request, stream=False):
                done = any(p.function_response for c in llm_request.contents for p in (c.parts or []))
                part = types.Part(text="done") if done else types.Part(function_call=types.FunctionCall(name="refund", args={"order_id": "o1"}))
                yield resp.LlmResponse(content=types.Content(role="model", parts=[part]))

        def refund(order_id: str) -> dict:
            """Refund an order."""
            effects.append(order_id)
            return {"status": "ok"}

        runner = runners.InMemoryRunner(agent=agents.LlmAgent(name="desk", model=Scripted(), tools=[refund]), app_name="t")

        async def go():
            session = await runner.session_service.create_session(app_name="t", user_id="u")
            msg = types.Content(role="user", parts=[types.Part(text="refund")])
            return [e async for e in runner.run_async(user_id="u", session_id=session.id, new_message=msg)]

        return asyncio.run(go())

    def test_a_tool_call_is_offered_and_a_lost_request_and_reply_take_the_error_path(self):
        effects = []
        self.assertTrue(self.state["active"], self.state)
        self.run_agent(effects)
        self.assertEqual((offered(), effects), (["refund"], ["o1"]))
        self.assertTrue(World.calls[0]["framework"].startswith("google-adk/"))
        World.directives.append("lost-request")
        self.run_agent(effects)
        self.assertEqual(effects, ["o1"], "a lost request never runs the tool")
        World.directives.append("lost-reply")
        self.run_agent(effects)
        self.assertEqual(effects, ["o1", "o1"], "a lost reply runs it")
        self.assertEqual(World.outcomes[-1]["fault"], "lost-reply")


if __name__ == "__main__":
    unittest.main()


class CrewTaskInputs(unittest.TestCase):
    """The task's text reaches the crew through the input key its placeholders name (no crewai needed)."""

    class Item:
        def __init__(self, **kw):
            self.__dict__.update(dict(description="", expected_output="", role="", goal="", backstory="")); self.__dict__.update(kw)

    def crew(self, *descriptions):
        T = self.Item
        return type("Crew", (), {"tasks": [T(description=d) for d in descriptions], "agents": [T(role="Clerk")]})()

    def test_the_request_placeholder_takes_the_task_text(self):
        inputs, how = g.crew_inputs(self.crew("{request}"), {"request": "pr-1"}, "Order pr-3, 2400.00")
        self.assertEqual(inputs, {"request": "Order pr-3, 2400.00"})
        self.assertIn("'request'", how)

    def test_the_usual_names_come_first_and_other_given_inputs_stay(self):
        inputs, _ = g.crew_inputs(self.crew("{order} {task}"), {"order": "o-1"}, "do it")
        self.assertEqual(inputs, {"order": "o-1", "task": "do it"})

    def test_a_single_unusual_placeholder_takes_it(self):
        inputs, _ = g.crew_inputs(self.crew("Handle {ticket}"), None, "refund it")
        self.assertEqual(inputs, {"ticket": "refund it"})

    def test_no_key_found_leaves_the_inputs_and_says_so(self):
        inputs, how = g.crew_inputs(self.crew("{order} {note}"), {"order": "o-1"}, "refund it")
        self.assertEqual(inputs, {"order": "o-1", "note": "geometer-example"})
        self.assertIn("not passed", how)

    def test_no_task_text_is_what_it_was(self):
        inputs, how = g.crew_inputs(self.crew("{request}"), None, None)
        self.assertEqual(inputs, {"request": "geometer-example"})
        self.assertIn("no task text", how)
