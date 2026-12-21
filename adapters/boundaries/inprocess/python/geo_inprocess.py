"""Geometer's in-process tool hook for agents written with the OpenAI Agents SDK (ADR-0042).

Tools of these agents are functions that run inside the agent's own process, so no network call
shows Geometer that a tool ran. Geometer's driver imports this module before the project's agent
module (the project's files are not changed) and every function tool the SDK builds is wrapped:

1. Before the tool runs, the call (tool name, arguments, where the tool is defined) is sent to the
   tool world over HTTP. Geometer's controlled gateway holds it like any other tool call, so Explore
   decides when it runs and which of its alternatives happens.
2. The gateway's answer says which alternative was chosen: run the tool; fail before it runs (a lost
   request); or run it and then fail as if its reply had been lost (the effect happened, the agent is
   told the call timed out).
3. After the tool, what happened is reported: returned or raised, a digest and a short preview of the
   result, and which fields of the agent's run context the call changed. The run context is the state
   the SDK hands to tools; a change there is observed by this hook, inside the agent's process, so it
   is recorded as inferred evidence, never as a confirmed effect. Anything else a tool does (files,
   databases, other services) is not observed here; calls to services the tool world answers are
   observed by its gateways as usual.

A synthetic failure takes the SDK's own error path (the tool's failure policy), so the model sees what
it would see if the tool itself had timed out. Tool calls are run one at a time while observed.
Nothing here is active unless GEO_INPROCESS_URL is set (Geometer sets it in its sandbox only).
"""

import asyncio
import contextvars
import functools
import hashlib
import importlib
import inspect
import json
import os
import re
import sys
import threading
import time
import urllib.error
import urllib.request

URL = os.environ.get("GEO_INPROCESS_URL", "").rstrip("/")
FRAMEWORK = "openai-agents"
# SDK versions this hook was qualified against (exact capture: the SDK's own invoker is kept and only
# its implementation is wrapped). Other versions with the same public FunctionTool shape are wrapped
# approximately (the failure message is the SDK's default one) and say so.
TESTED = ("0.24.0",)
TIMEOUT_S = float(os.environ.get("GEO_INPROCESS_TIMEOUT_S", "900"))
MARK = "__geo_inprocess__"
SECRET = re.compile(r"(key|token|secret|password|passwd|authorization|credential)", re.I)

state = {
    "active": False,
    "run": None,
    "version": None,
    "capture": None,
    "reason": None,
    "wrapped": {},
    "sources": {},
    "calls": 0,
}
_opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def _say(msg):
    sys.stderr.write("geometer in-process hook: " + msg + "\n")
    sys.stderr.flush()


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


def safe_name(name):
    return re.sub(r"[^A-Za-z0-9_.-]", "_", str(name or "tool"))[:80] or "tool"


def _version(package="openai-agents", module="agents"):
    try:
        import importlib.metadata as md

        return md.version(package)
    except Exception:
        try:
            return getattr(importlib.import_module(module), "__version__", None)
        except Exception:
            return None


# ------------------------------------------------------------------------------------------- run context


def snap(o, depth=0):
    """A JSON-able picture of a run context: models, dataclasses, plain objects; callables and private
    fields left out, bounded in depth and size."""
    if depth > 6:
        return "..."
    if o is None or isinstance(o, (bool, int, float)):
        return o
    if isinstance(o, str):
        return o[:500]
    if isinstance(o, (list, tuple, set)):
        return [snap(x, depth + 1) for x in list(o)[:100]]
    if isinstance(o, dict):
        return {str(k): snap(v, depth + 1) for k, v in list(o.items())[:200]}
    fields = getattr(type(o), "model_fields", None)
    if isinstance(fields, dict):
        return {k: snap(getattr(o, k, None), depth + 1) for k in list(fields)[:200]}
    d = getattr(o, "__dict__", None)
    if isinstance(d, dict):
        return {k: snap(v, depth + 1) for k, v in list(d.items())[:200] if not k.startswith("_") and not callable(v)}
    return "<%s>" % type(o).__name__


def _flat(v, prefix, out):
    if isinstance(v, dict):
        if not v:
            out[prefix or "."] = "{}"
        for k, x in v.items():
            _flat(x, (prefix + "." if prefix else "") + k, out)
    elif isinstance(v, list):
        out[prefix or "."] = json.dumps(v, sort_keys=True, default=str)
    else:
        out[prefix or "."] = json.dumps(v, default=str)
    return out


def changes(before, after):
    """Fields of the run context a call changed: [{field, before, after}] (short previews; values of
    secret-looking fields are not kept)."""
    a, b = _flat(before, "", {}), _flat(after, "", {})
    out = []
    for k in sorted(set(a) | set(b)):
        if a.get(k) != b.get(k):
            hide = bool(SECRET.search(k))
            out.append(
                {
                    "field": k,
                    "before": None if hide else (a.get(k) or "")[:80],
                    "after": None if hide else (b.get(k) or "")[:80],
                }
            )
    return out[:40]


def _source(fn):
    try:
        f = inspect.getsourcefile(fn) or inspect.getfile(fn)
        line = fn.__code__.co_firstlineno
        if f.startswith("/app/"):
            f = f[len("/app/"):]
        return "%s:%d" % (f, line)
    except Exception:
        return None


def _caller_source():
    """Where a tool is defined, when the SDK does not keep the function: the first frame outside the
    SDK and the standard library."""
    for fr in inspect.stack()[2:40]:
        f = fr.filename
        if "/site-packages/" in f or "/lib/python" in f or f.endswith("geo_inprocess.py") or f.startswith("<"):
            continue
        return "%s:%d" % (f[len("/app/"):] if f.startswith("/app/") else f, fr.lineno)
    return None


# -------------------------------------------------------------------------------------------- one call


class LostReply(TimeoutError):
    """The tool ran; Geometer withholds its reply, as a dropped network reply would."""


async def _failure(tool, ctx, exc):
    """The SDK's own error path for an exception the tool raised (approximate capture only)."""
    t = importlib.import_module("agents.tool")
    f = getattr(t, "maybe_invoke_function_tool_failure_error_function", None)
    if f is not None:
        r = await f(function_tool=tool, context=ctx, error=exc)
        if r is None:
            raise exc
        return r
    d = getattr(t, "default_tool_error_function", None)
    if d is None:
        raise exc
    return d(ctx, exc)


def _preview(result):
    try:
        text = result if isinstance(result, str) else json.dumps(result, default=str)
    except Exception:
        text = repr(result)
    return text[:200], "sha256:" + hashlib.sha256(text.encode("utf-8", "replace")).hexdigest()


def _outcome(name, call, outcome, error, result, started, source, fault, context, changed):
    """The report of one finished call, as the tool world's `/__geo/inprocess/outcome` takes it."""
    preview, digest = _preview(result) if outcome == "returned" else (None, None)
    return {
        "run": state["run"],
        "call": call,
        "tool": name,
        "outcome": outcome,
        "error": error,
        "result_preview": preview,
        "result_digest": digest,
        "context": "observed" if context is not None else "none",
        "changed": changed,
        "seconds": round(time.time() - started, 3),
        "source": source,
        "fault": fault,
    }


class _Serial:
    """One observed call at a time across threads and event loops (an asyncio lock binds to the first loop that waits
    on it, and some frameworks run each tool on a loop of its own): the process-wide lock is taken in a worker thread."""

    async def __aenter__(self):
        await asyncio.to_thread(_slock.acquire)

    async def __aexit__(self, *exc):
        _slock.release()


async def observed_call(name, source, run_tool, ctx, input_json, on_fault):
    """Offer one call, then do what the gateway decided. `run_tool()` runs the tool itself; `on_fault(exc)`
    turns a synthetic failure into what the framework does with a failing tool."""
    if not state["active"] or not state["run"]:
        return await run_tool()
    async with _Serial():
        state["calls"] += 1
        try:
            args = json.loads(input_json) if isinstance(input_json, str) and input_json else (input_json or {})
        except ValueError:
            args = {"$raw": str(input_json)[:2000]}
        if not isinstance(args, dict):
            args = {"$value": args}
        context = getattr(ctx, "context", None)
        before = snap(context) if context is not None else None
        headers = {"x-geo-inprocess-framework": "%s/%s" % (FRAMEWORK, state["version"] or "unknown")}
        if source:
            headers["x-geo-inprocess-source"] = source
        try:
            _, h, body = await asyncio.to_thread(
                _request, "/runs/%s/tools/%s" % (state["run"], safe_name(name)), args, headers
            )
        except (urllib.error.URLError, OSError, ConnectionError) as e:
            # The trial ended without this call being let through (the agent is about to be stopped), or
            # the tool world is gone: the call fails without running the tool.
            return await on_fault(ConnectionError("The connection was closed: %s" % e))
        fault = h.get("x-geo-inprocess-fault")
        call = body.get("call")
        if fault == "lost-request":
            return await on_fault(TimeoutError("The request timed out. Please try again."))
        started = time.time()
        outcome, error, result, raised = "returned", None, None, None
        try:
            result = await run_tool()
        except Exception as e:  # reported, then re-raised to the framework unchanged
            outcome, error, raised = "raised", "%s: %s" % (type(e).__name__, str(e)[:300]), e
        after = snap(context) if context is not None else None
        changed = changes(before, after) if context is not None else []
        report = _outcome(name, call, outcome, error, result, started, source, fault, context, changed)
        try:
            await asyncio.to_thread(_request, "/__geo/inprocess/outcome", report, None, 30)
        except Exception as e:
            _say("could not report the outcome of %s: %s" % (name, e))
        if fault == "lost-reply":
            return await on_fault(LostReply("The request timed out. Please try again."))
        if raised is not None:
            raise raised
        return result


# ---------------------------------------------------------------------------------------- the SDK hook


def _wrap(tool):
    """Wrap one FunctionTool (idempotent)."""
    inv = getattr(tool, "on_invoke_tool", None)
    if inv is None or getattr(inv, MARK, False):
        return
    name = getattr(tool, "name", "tool")
    fn = None
    try:
        fn = tool.__wrapped__
    except Exception:
        fn = None
    source = (_source(fn) if fn is not None else None) or _caller_source()
    impl = getattr(inv, "_invoke_tool_impl", None)
    if impl is not None and not getattr(impl, MARK, False):
        # Exact capture: the SDK's invoker (validation, approvals, failure policy) stays; its
        # implementation is observed. A synthetic failure is raised inside it, so the tool's own failure
        # policy turns it into what the model sees.
        async def hooked_impl(ctx, input_json):
            async def run_tool():
                return await impl(ctx, input_json)

            async def on_fault(exc):
                raise exc

            return await observed_call(name, source, run_tool, ctx, input_json, on_fault)

        try:
            functools.update_wrapper(hooked_impl, impl)
        except Exception:
            pass
        setattr(hooked_impl, MARK, True)
        inv._invoke_tool_impl = hooked_impl
        setattr(inv, MARK, True)
        state["wrapped"][name] = {"source": source, "capture": "exact"}
        return

    # Approximate capture (an SDK whose invoker has another shape): the public invoker is wrapped and a
    # synthetic failure becomes the SDK's default error text.
    async def hooked(ctx, input_json):
        async def run_tool():
            return await inv(ctx, input_json)

        async def on_fault(exc):
            return await _failure(tool, ctx, exc)

        return await observed_call(name, source, run_tool, ctx, input_json, on_fault)

    setattr(hooked, MARK, True)
    tool.on_invoke_tool = hooked
    state["wrapped"][name] = {"source": source, "capture": "approximate"}


def install():
    """Patch the SDK so every FunctionTool built from now on is observed. Call before importing the
    project's agent module. Returns the hook's state (`active`, `reason` when it is not)."""
    if not URL:
        state["reason"] = "GEO_INPROCESS_URL is not set (the hook is only active in Geometer's sandbox)"
        return state
    state["version"] = _version()
    try:
        tool_mod = importlib.import_module("agents.tool")
        ft = getattr(tool_mod, "FunctionTool")
    except Exception as e:
        state["reason"] = "the OpenAI Agents SDK could not be imported (%s)" % e
        return state
    fields = getattr(ft, "__dataclass_fields__", {})
    if "on_invoke_tool" not in fields:
        state["reason"] = "this version of the OpenAI Agents SDK (%s) has no FunctionTool.on_invoke_tool, so its tools cannot be wrapped" % state["version"]
        return state
    state["capture"] = "exact" if hasattr(tool_mod, "_FailureHandlingFunctionToolInvoker") else "approximate"
    orig_init = ft.__init__
    if not getattr(orig_init, MARK, False):

        @functools.wraps(orig_init)
        def __init__(self, *a, **k):
            orig_init(self, *a, **k)
            try:
                _wrap(self)
            except Exception as e:  # never break the agent: an unwrapped tool is reported as not observed
                _say("could not wrap a tool: %s" % e)

        setattr(__init__, MARK, True)
        ft.__init__ = __init__
    state["active"] = True
    return state


def _not_observed(agent):
    out = []
    for t in getattr(agent, "tools", None) or []:
        cls = type(t).__name__
        tn = getattr(t, "name", None) or cls
        if getattr(getattr(t, "on_invoke_tool", None), MARK, False) or tn in state["wrapped"]:
            continue
        if cls in ("WebSearchTool", "FileSearchTool", "CodeInterpreterTool", "ImageGenerationTool", "HostedMCPTool", "ToolSearchTool"):
            why = "runs on the model provider's servers (a hosted tool), not in the agent's process"
        elif cls in ("ComputerTool", "LocalShellTool", "ShellTool", "ApplyPatchTool"):
            why = "acts on the computer through the SDK's own runner, which this hook does not observe yet"
        elif hasattr(t, "on_invoke_tool"):
            why = "a function tool built before Geometer's hook was installed"
        else:
            why = "%s is not a function tool" % cls
        out.append({"tool": tn, "why": why})
    for s in getattr(agent, "mcp_servers", None) or []:
        out.append({"tool": "MCP server %s" % (getattr(s, "name", None) or type(s).__name__),
                    "why": "its tools are listed when the agent runs; calls to them are not observed by this hook"})
    return out


def hello(agents_by_name):
    """Register this process with the tool world once the project's agents are built: which tools are
    observed (with where each is defined) and which are not, and why. Returns the hook's state."""
    if not state["active"]:
        return state
    seen, todo, not_observed = set(), list(agents_by_name.values()), []
    while todo:
        a = todo.pop()
        if id(a) in seen:
            continue
        seen.add(id(a))
        not_observed += [dict(x, agent=getattr(a, "name", "?")) for x in _not_observed(a)]
        for h in getattr(a, "handoffs", None) or []:
            target = h if hasattr(h, "tools") else getattr(h, "agent", None)
            if target is not None and hasattr(target, "tools"):
                todo.append(target)
    body = {
        "framework": FRAMEWORK,
        "version": state["version"],
        "tested": state["version"] in TESTED,
        "capture": state["capture"],
        "runtime": "python %d.%d" % sys.version_info[:2],
        "observed": [{"tool": n, "source": w["source"], "capture": w["capture"]} for n, w in sorted(state["wrapped"].items())],
        "not_observed": not_observed,
        "pid": os.getpid(),
    }
    try:
        _, _, r = _request("/__geo/inprocess/hello", body, None, 30)
        state["run"] = r.get("run") or "r0"
    except Exception as e:
        state["active"] = False
        state["reason"] = "the tool world did not answer (%s); tools run unobserved" % e
        _say(state["reason"])
    return state


# ------------------------------------------------------------------- other Python frameworks (tool kits, Temporal)
#
# The same protocol for agents that are not OpenAI Agents SDK agents. `use_framework` names the framework before
# anything is wrapped; `hello_tools` registers the process with the tools the driver knows of.

_slock = threading.Lock()


def use_framework(name, package, module=None, tested=()):
    """Say which framework the hook is observing (the calls' `x-geo-inprocess-framework` header and the hello)."""
    global FRAMEWORK, TESTED
    FRAMEWORK, TESTED = name, tuple(tested)
    state["version"] = _version(package, module or package)
    state["capture"] = "exact"
    if not URL:
        state["reason"] = "GEO_INPROCESS_URL is not set (the hook is only active in Geometer's sandbox)"
        return False
    state["active"] = True
    return True


def state_digests(o, depth=0, path="", out=None):
    """A picture of a large in-memory state (a tool kit's database) that does not cap how many records it sees: one
    short digest per record, two or three levels down (`reservations.ABC123`). A changed record shows as a changed
    digest wherever it is, which `changes` then lists."""
    out = {} if out is None else out
    if o is None:
        return out
    dump = getattr(o, "model_dump", None)
    if callable(dump):
        try:
            o = dump(mode="python")
        except Exception:
            o = snap(o)
    elif not isinstance(o, (dict, list, tuple, str, int, float, bool)):
        o = snap(o)
    if isinstance(o, dict) and depth < 2:
        for k, v in o.items():
            state_digests(v, depth + 1, (path + "." if path else "") + str(k), out)
    else:
        text = json.dumps(o, sort_keys=True, default=str)
        out[path or "."] = "sha256:" + hashlib.sha256(text.encode("utf-8", "replace")).hexdigest()[:16]
    return out


def observed_call_sync(name, source, run_tool, args, on_fault, context=None):
    """`observed_call` for a tool the framework calls as a plain function (no event loop, no run context). `context`
    is the in-memory state the tool works on (a tool kit's database), when there is one: what the call changed in it
    is reported as the process's own (inferred) evidence of its effect."""
    if not state["active"] or not state["run"]:
        return run_tool()
    with _slock:
        state["calls"] += 1
        headers = {"x-geo-inprocess-framework": "%s/%s" % (FRAMEWORK, state["version"] or "unknown")}
        if source:
            headers["x-geo-inprocess-source"] = source
        try:
            _, h, body = _request("/runs/%s/tools/%s" % (state["run"], safe_name(name)), args, headers)
        except (urllib.error.URLError, OSError, ConnectionError) as e:
            return on_fault(ConnectionError("The connection was closed: %s" % e))
        fault, call = h.get("x-geo-inprocess-fault"), body.get("call")
        if fault == "lost-request":
            return on_fault(TimeoutError("The request timed out. Please try again."))
        started = time.time()
        outcome, error, result, raised = "returned", None, None, None
        before = state_digests(context) if context is not None else None
        try:
            result = run_tool()
        except Exception as e:  # reported, then re-raised to the framework unchanged
            outcome, error, raised = "raised", "%s: %s" % (type(e).__name__, str(e)[:300]), e
        changed = changes(before, state_digests(context)) if context is not None else []
        report = _outcome(name, call, outcome, error, result, started, source, fault, context, changed)
        try:
            _request("/__geo/inprocess/outcome", report, None, 30)
        except Exception as e:
            _say("could not report the outcome of %s: %s" % (name, e))
        if fault == "lost-reply":
            return on_fault(LostReply("The request timed out. Please try again."))
        if raised is not None:
            raise raised
        return result


def hello_tools(observed, not_observed=()):
    """Register this process: `observed` maps a tool name to where it is defined (`file:line`)."""
    if not state["active"]:
        return state
    body = {
        "framework": FRAMEWORK,
        "version": state["version"],
        "tested": state["version"] in TESTED,
        "capture": state["capture"],
        "runtime": "python %d.%d" % sys.version_info[:2],
        "observed": [{"tool": n, "source": s, "capture": "exact"} for n, s in sorted(observed.items())],
        "not_observed": list(not_observed),
        "pid": os.getpid(),
    }
    try:
        _, _, r = _request("/__geo/inprocess/hello", body, None, 30)
        state["run"] = r.get("run") or "r0"
        state["wrapped"] = {n: {"source": s, "capture": "exact"} for n, s in observed.items()}
        state["sources"] = dict(observed)
    except Exception as e:
        state["active"] = False
        state["reason"] = "the tool world did not answer (%s); tools run unobserved" % e
        _say(state["reason"])
    return state


def install_toolkit(package, module, cls="ToolKitBase"):
    """tau-bench style tool kits: every `use_tool(name, **arguments)` of a `ToolKitBase` is offered first. A synthetic
    failure is raised as an exception, which the harness hands back to the model as the tool's error."""
    if not use_framework("tool-kit", package):
        return state
    try:
        base = getattr(importlib.import_module(module), cls)
    except Exception as e:
        state["active"], state["reason"] = False, "the tool kit class could not be imported (%s)" % e
        return state
    orig = base.use_tool
    if getattr(orig, MARK, False):
        return state

    @functools.wraps(orig)
    def use_tool(self, tool_name, **kwargs):
        def fail(exc):
            raise exc

        try:
            source = _source(self.tools[tool_name])
        except Exception:
            source = None
        return observed_call_sync(
            tool_name, source, lambda: orig(self, tool_name, **kwargs), snap(kwargs), fail, getattr(self, "db", None)
        )

    setattr(use_tool, MARK, True)
    base.use_tool = use_tool
    return state


def _activity_args(fn, args):
    """Named arguments of an activity call: one dataclass or dict argument stands for its fields."""
    try:
        names = [p for p in inspect.signature(fn).parameters if p != "self"]
    except (TypeError, ValueError):
        names = []
    if len(args) == 1:
        one = snap(args[0])
        if isinstance(one, dict):
            return one
    return {(names[i] if i < len(names) else "arg%d" % i): snap(a) for i, a in enumerate(args)}


def temporal_interceptor():
    """A Temporal worker interceptor: every activity attempt is offered before it runs, so Explore can fail it
    before it runs or run it and withhold its reply (Temporal then retries it, as it would a lost reply)."""
    worker = importlib.import_module("temporalio.worker")

    class Inbound(worker.ActivityInboundInterceptor):
        async def execute_activity(self, input):
            name = getattr(importlib.import_module("temporalio.activity").info(), "activity_type", None) or getattr(
                input.fn, "__name__", "activity"
            )

            async def run_tool():
                return await self.next.execute_activity(input)

            async def on_fault(exc):
                raise exc

            return await observed_call(name, _source(input.fn), run_tool, None, _activity_args(input.fn, input.args), on_fault)

    class Hook(worker.Interceptor):
        def intercept_activity(self, next):
            return Inbound(next)

    return Hook()


# ------------------------------------------------------------------- workflows that wait for a person (Temporal)

# Handlers that say no, stop or give up are not Geometer's choice: it answers what a workflow waits for in the way
# that lets the work go on, and says so.
_REFUSAL = re.compile(r"(cancel|abort|reject|den(y|ied)|declin|stop|kill|terminat|fail|pause|shutdown|close)", re.I)
_ANSWERISH = re.compile(r"(answer|reply|response|choice|decision|confirm|approv|consent)", re.I)
_NOTEISH = re.compile(r"(note|reason|comment|message|text|detail)", re.I)


def _find_key(o, key, depth=0):
    """The first non-empty value stored under `key` anywhere in a nested value (a query's picture of the workflow)."""
    if depth > 6:
        return None
    if isinstance(o, dict):
        v = o.get(key)
        if v not in (None, "", [], {}):
            return v
        for x in o.values():
            r = _find_key(x, key, depth + 1)
            if r is not None:
                return r
    elif isinstance(o, list):
        for x in o[:20]:
            r = _find_key(x, key, depth + 1)
            if r is not None:
                return r
    return None


def _plain(v, depth=0):
    """A query result as plain JSON-able data (dataclasses and models included)."""
    if depth > 6:
        return None
    if dataclasses_is(v):
        import dataclasses

        return _plain(dataclasses.asdict(v), depth + 1)
    dump = getattr(v, "model_dump", None)
    if callable(dump):
        try:
            return _plain(dump(), depth + 1)
        except Exception:
            return None
    if isinstance(v, dict):
        return {str(k): _plain(x, depth + 1) for k, x in v.items()}
    if isinstance(v, (list, tuple, set)):
        return [_plain(x, depth + 1) for x in list(v)[:50]]
    if v is None or isinstance(v, (bool, int, float, str)):
        return v
    return str(v)[:200]


def dataclasses_is(v):
    try:
        import dataclasses

        return dataclasses.is_dataclass(v) and not isinstance(v, type)
    except Exception:
        return False


def _value_for(name, hint, depth=0):
    """A value of a declared type for a handler's argument: the answer that lets the work go on."""
    import dataclasses
    import typing

    origin = typing.get_origin(hint)
    if origin is typing.Union or str(origin) == "<class 'types.UnionType'>":
        inner = [a for a in typing.get_args(hint) if a is not type(None)]
        return _value_for(name, inner[0], depth + 1) if inner else None
    if hint is bool:
        return True
    if hint is int:
        return 1
    if hint is float:
        return 1.0
    if hint is str or hint is None or hint is inspect.Parameter.empty:
        if _ANSWERISH.search(name):
            return "yes"
        if _NOTEISH.search(name):
            return "approved by Geometer's simulated person"
        return "geometer-example"
    if origin in (list, set, tuple) or hint in (list, set, tuple):
        return []
    if origin is dict or hint is dict:
        return {}
    if isinstance(hint, type) and dataclasses.is_dataclass(hint) and depth < 3:
        try:
            hints = typing.get_type_hints(hint)
        except Exception:
            hints = {}
        out = {}
        for f in dataclasses.fields(hint):
            if f.default is dataclasses.MISSING and f.default_factory is dataclasses.MISSING:
                out[f.name] = _value_for(f.name, hints.get(f.name), depth + 1)
        return out
    return None


def handler_arguments(fn, state):
    """What Geometer sends to a signal or update handler `fn`: each required parameter from the workflow's own
    queries (`state`: a value stored under the parameter's name or `suggested_<name>`), else from its type. Returns
    (arguments, why) where `why` names the source of each, or (None, None) when a parameter has no value."""
    import typing

    try:
        params = [p for n, p in inspect.signature(fn).parameters.items() if n != "self"]
    except (TypeError, ValueError):
        return None, None
    try:
        hints = typing.get_type_hints(fn)
    except Exception:
        hints = {}
    args, why = [], []
    for p in params:
        if p.default is not inspect.Parameter.empty or p.kind in (p.VAR_POSITIONAL, p.VAR_KEYWORD):
            break
        found = _find_key(state, p.name)
        if found is not None:
            args.append(found)
            why.append("%s from what the workflow's own queries showed" % p.name)
            continue
        found = _find_key(state, "suggested_" + p.name)
        if found is not None:
            args.append(found)
            why.append("%s from the workflow's own suggested answer" % p.name)
            continue
        v = _value_for(p.name, hints.get(p.name, p.annotation))
        if v is None:
            return None, None
        args.append(v)
        why.append("%s chosen by Geometer from its type" % p.name)
    return args, why


async def temporal_unblock(handle, workflow_cls, handlers, sent, limit=8):
    """A workflow stands still, waiting for a person. Read its zero-argument queries, then send ONE of its signals or
    updates with arguments built by `handler_arguments`, and say what was sent. `handlers` are the workflow's
    handlers as `{kind, method, name}`; `sent` is the list of (name, arguments) already sent, which is added to.
    Returns the choice made (`{kind, name, arguments, why}`) or None when there is nothing left to send."""
    if len(sent) >= limit:
        return None
    state = {}
    for h in handlers:
        if h["kind"] != "query":
            continue
        fn = getattr(workflow_cls, h["method"], None)
        if fn is None or [p for n, p in inspect.signature(fn).parameters.items() if n != "self"]:
            continue
        try:
            state[h["name"]] = _plain(await asyncio.wait_for(handle.query(h["name"]), 5))
        except Exception:
            continue
    best = None
    for order, h in enumerate(handlers):
        if h["kind"] not in ("signal", "update") or _REFUSAL.search(h["name"]):
            continue
        fn = getattr(workflow_cls, h["method"], None)
        if fn is None:
            continue
        args, why = handler_arguments(fn, state)
        if args is None or (h["name"], json.dumps(args, sort_keys=True, default=str)) in sent:
            continue
        rank = (0 if any("workflow's own" in w or "queries" in w for w in why) else 1, order)
        if best is None or rank < best[0]:
            best = (rank, h, args, why)
    if best is None:
        return None
    _, h, args, why = best
    sent.append((h["name"], json.dumps(args, sort_keys=True, default=str)))
    try:
        if h["kind"] == "signal":
            await handle.signal(h["name"], args=args)
        else:
            await asyncio.wait_for(handle.execute_update(h["name"], args=args), 30)
    except Exception as e:
        return {"kind": h["kind"], "name": h["name"], "arguments": _plain(args), "why": why, "error": str(e)[:200]}
    return {"kind": h["kind"], "name": h["name"], "arguments": _plain(args), "why": why}


# ------------------------------------------------------------ agents built inside functions (OpenAI Agents SDK)


def _every_agent(agent):
    """The agent and every agent it hands off to (each once)."""
    seen, todo, out = set(), [agent], []
    while todo:
        a = todo.pop()
        if id(a) in seen or not hasattr(a, "tools"):
            continue
        seen.add(id(a))
        out.append(a)
        for h in getattr(a, "handoffs", None) or []:
            todo.append(h if hasattr(h, "tools") else getattr(h, "agent", None))
    return out


def watch_runs():
    """For a project that builds its agents inside functions: register with the tool world at the first run of an
    agent (`Runner.run`, `run_sync`, `run_streamed`), when its tools exist, and start that run without guardrails (they
    ask a model to judge, and the stand-in's answer is not a judgement). Returns the hook's state."""
    mod = importlib.import_module("agents")
    runner = mod.Runner
    done = []

    def prepare(agent):
        for a in _every_agent(agent):
            a.input_guardrails = []
            a.output_guardrails = []
        if not done:
            done.append(True)
            hello({getattr(agent, "name", "agent"): agent})

    for name in ("run", "run_sync", "run_streamed"):
        orig = getattr(runner, name, None)
        if orig is None or getattr(orig, MARK, False):
            continue
        if name == "run":

            async def wrapped(starting_agent, *a, __orig=orig, **k):
                prepare(starting_agent)
                return await __orig(starting_agent, *a, **k)

        else:

            def wrapped(starting_agent, *a, __orig=orig, **k):
                prepare(starting_agent)
                return __orig(starting_agent, *a, **k)

        setattr(wrapped, MARK, True)
        setattr(runner, name, staticmethod(wrapped))
    return state


# ------------------------------------------------------------------- Python agent frameworks with their own tool classes
#
# Each `install_*` below patches the one place its framework runs a tool and offers the call through the protocol
# above. A synthetic failure is raised where a failing tool body would raise, so the framework's own error policy (at
# the version in the image) decides what the model sees; nothing here turns an error into a message.

_nested = contextvars.ContextVar("geo_inprocess_nested", default=False)
_ARG_SKIP = ("self", "cls", "sanitize_inputs_outputs", "cancellation_token", "call_id", "config", "run_manager", "callbacks", "ctx", "context", "runtime", "state", "store", "tool_call_id")


def _raise(exc):
    raise exc


def _named_args(fn, args, kwargs):
    """The arguments of a tool call by name: positional ones from the function's signature; framework plumbing
    (run managers, configs, contexts) left out."""
    try:
        names = [p for p in inspect.signature(fn).parameters]
    except (TypeError, ValueError):
        names = []
    out = {}
    for i, a in enumerate(args):
        n = names[i] if i < len(names) else "arg%d" % i
        if n not in _ARG_SKIP:
            out[n] = snap(a)
    for k, v in kwargs.items():
        if k not in _ARG_SKIP:
            out[k] = snap(v)
    # A tool handed its whole input as one mapping (`handler(args)`, `run_json(args)`, `invoke(arguments=...)`).
    if len(out) == 1:
        (key, only), = out.items()
        if isinstance(only, dict) and key in ("args", "arguments", "input", "tool_input", "kwargs"):
            return only
    return out


def source_of(name, fn=None):
    """Where a tool is defined: the function's own file and line, else the driver's reading of the project."""
    return (_source(fn) if fn is not None else None) or state["sources"].get(name)


def wrap_method(f, name_of, fn_of=None, context_of=None, failure=None, args_of=None):
    """Wrap a tool-running method `f(self, *args, **kwargs)` (sync or async). `name_of(self)` is the tool's name,
    `fn_of(self)` the function it runs (for the source), `context_of(self)` the state the call may change, `failure(self, exc)` what the framework returns for a failed
    tool when it does not expect an exception (default: raise), `args_of(self)` the call's arguments when they are not
    the method's own (Agno keeps them on the call). A call made
    inside an observed call (a framework's sync path run by its async path) is not offered twice."""
    if getattr(f, MARK, False):
        return f

    def parts(self, a, k):
        name = name_of(self)
        fn = fn_of(self) if fn_of else None
        args = snap(args_of(self)) if args_of else _named_args(fn, a, k) if fn else _named_args(f, (self,) + tuple(a), k)
        return name, source_of(name, fn), args

    if inspect.iscoroutinefunction(f):

        @functools.wraps(f)
        async def wrapped(self, *a, **k):
            if _nested.get() or not state["active"] or not state["run"]:
                return await f(self, *a, **k)
            name, source, args = parts(self, a, k)
            token = _nested.set(True)
            async def fail(exc):
                return failure(self, exc) if failure else _raise(exc)

            try:
                return await observed_call(name, source, lambda: f(self, *a, **k), None, args, fail)
            finally:
                _nested.reset(token)

    else:

        @functools.wraps(f)
        def wrapped(self, *a, **k):
            if _nested.get() or not state["active"] or not state["run"]:
                return f(self, *a, **k)
            name, source, args = parts(self, a, k)
            token = _nested.set(True)
            def fail(exc):
                return failure(self, exc) if failure else _raise(exc)

            try:
                return observed_call_sync(
                    name, source, lambda: f(self, *a, **k), args, fail, context_of(self) if context_of else None
                )
            finally:
                _nested.reset(token)

    setattr(wrapped, MARK, True)
    return wrapped


def build_value(t, depth=0):
    """A value for a declared type (an agent's dependencies or context): the class if it builds with no arguments, else
    an object holding each annotated field built the same way; None when there is no type."""
    import types as _types
    import typing

    if depth > 3 or not isinstance(t, type) or t is type(None):
        return None
    try:
        return t()
    except Exception:
        pass
    try:
        hints = typing.get_type_hints(t)
    except Exception:
        hints = {}
    values = {n: build_value(a, depth + 1) for n, a in hints.items()}
    construct = getattr(t, "model_construct", None)
    if callable(construct):
        try:
            return construct(**{k: v for k, v in values.items() if v is not None})
        except Exception:
            pass
    return _types.SimpleNamespace(**values)


# The names a crew's input for the request itself usually has, most specific first.
_TASK_KEYS = ("task", "request", "query", "prompt", "input", "question", "message", "instruction", "topic")


def crew_task_key(names, given=None):
    """The input key that takes the task's text: the first of `_TASK_KEYS` that the crew's placeholders (or the project's
    own inputs) have, else the only placeholder there is, else None."""
    pool = {n.lower(): n for n in list(names) + list(given or {})}
    for k in _TASK_KEYS:
        if k in pool:
            return pool[k]
    return next(iter(names)) if len(names) == 1 else None


def crew_inputs(crew, given=None, task=None):
    """The inputs a crew's `{placeholders}` ask for (in its agents' and tasks' text): the project's own when it gave any,
    else a fixed example value for each. When the run's task has text, it goes in the key `crew_task_key` finds;
    with no such key the task text is not passed, and a line on stderr says so. Returns (inputs, what was done)."""
    texts = []
    for item in list(getattr(crew, "tasks", None) or []) + list(getattr(crew, "agents", None) or []):
        for field in ("description", "expected_output", "role", "goal", "backstory"):
            texts.append(str(getattr(item, field, "") or ""))
    names = sorted(set(re.findall(r"\{(\w+)\}", "\n".join(texts))))
    out = {n: "geometer-example" for n in names}
    out.update(given or {})
    if not task:
        return out, "no task text: the crew's own inputs"
    key = crew_task_key(names, given)
    if key is None:
        return out, "the task text was not passed: no input key found among " + (", ".join(names) or "no placeholders")
    out[key] = task
    return out, "the task text is the crew's input '" + key + "'"


def _all_subclasses(cls, seen=None):
    seen = set() if seen is None else seen
    for c in cls.__subclasses__():
        if c not in seen:
            seen.add(c)
            _all_subclasses(c, seen)
    return seen


def patch_family(base, attrs, patch):
    """Apply `patch(cls, attr)` to every class of a family that defines one of `attrs` itself: the base, the classes
    that exist now, and those defined later (a pydantic model's `__pydantic_init_subclass__`, else `__init_subclass__`)."""

    def each(cls):
        for a in attrs:
            f = cls.__dict__.get(a)
            if f is not None and callable(f) and not getattr(f, MARK, False) and not getattr(f, "__isabstractmethod__", False):
                patch(cls, a)

    each(base)
    for c in _all_subclasses(base):
        each(c)
    hook = "__pydantic_init_subclass__" if hasattr(base, "__pydantic_init_subclass__") else "__init_subclass__"
    orig = getattr(base, hook)

    def later(cls, *a, **k):
        orig.__func__(cls, *a, **k) if hasattr(orig, "__func__") else orig(*a, **k)
        each(cls)

    setattr(base, hook, classmethod(later))


def _tool_fn(tool):
    """The function behind a LangChain tool, when it keeps one."""
    return getattr(tool, "func", None) or getattr(tool, "coroutine", None)


def install_langchain():
    """LangGraph and LangChain agents: every `BaseTool` runs its `_run` or `_arun` (sync or async, from `invoke`,
    `ainvoke`, a `ToolNode`, `create_react_agent` or `create_agent`), so those are offered first. A tool that raises
    takes the project's own `handle_tool_error` / `handle_tool_errors` policy."""
    if not use_framework("langgraph", "langgraph", "langgraph", TESTED_FRAMEWORKS["langgraph"]):
        return state
    try:
        base = importlib.import_module("langchain_core.tools").BaseTool
    except Exception as e:
        state["active"], state["reason"] = False, "langchain-core could not be imported (%s)" % e
        return state

    def patch(cls, attr):
        setattr(cls, attr, wrap_method(cls.__dict__[attr], lambda t: getattr(t, "name", type(t).__name__), _tool_fn))

    patch_family(base, ("_run", "_arun"), patch)
    return state


def install_pydantic_ai():
    """Pydantic AI agents: a capability whose `wrap_tool_execute` offers every function-tool call (the framework's own
    hook for it) is added to each `Agent` as it is built. An exception from the hook leaves the run the way a failing
    tool body does. Versions without capabilities are not hooked, and the report says so."""
    if not use_framework("pydantic-ai", "pydantic-ai-slim", "pydantic_ai", TESTED_FRAMEWORKS["pydantic-ai"]):
        return state
    try:
        caps = importlib.import_module("pydantic_ai.capabilities")
        agent_cls = importlib.import_module("pydantic_ai").Agent
        base = caps.AbstractCapability
    except Exception as e:
        state["active"] = False
        state["reason"] = "this version of Pydantic AI (%s) has no capability hooks for tools, so its tools are not observed (%s)" % (state["version"], e)
        return state

    class Geometer(base):
        async def wrap_tool_execute(self, ctx, *, call, tool_def, args, handler):
            if not state["active"] or not state["run"] or _nested.get():
                return await handler(args)
            token = _nested.set(True)
            try:
                return await observed_call(call.tool_name, source_of(call.tool_name), lambda: handler(args), None, snap(args), _raise)
            finally:
                _nested.reset(token)

    orig = agent_cls.__init__
    if not getattr(orig, MARK, False):

        @functools.wraps(orig)
        def __init__(self, *a, **k):
            k["capabilities"] = list(k.get("capabilities") or []) + [Geometer()]
            orig(self, *a, **k)

        setattr(__init__, MARK, True)
        agent_cls.__init__ = __init__
    return state


def install_crewai():
    """CrewAI agents: every `BaseTool` runs through `run`/`arun` (the native function-calling path) or `_run`/`_arun`
    (the older text path and `CrewStructuredTool`), so those are offered first. A tool that raises takes CrewAI's
    own policy: it reports the error to the agent and retries the call."""
    if not use_framework("crewai", "crewai", "crewai", TESTED_FRAMEWORKS["crewai"]):
        return state
    try:
        base = importlib.import_module("crewai.tools").BaseTool
    except Exception as e:
        state["active"], state["reason"] = False, "CrewAI could not be imported (%s)" % e
        return state

    def patch(cls, attr):
        setattr(cls, attr, wrap_method(cls.__dict__[attr], lambda t: getattr(t, "name", type(t).__name__), _tool_fn))

    patch_family(base, ("run", "arun", "_run", "_arun"), patch)
    # CrewAI runs the tool calls of one model turn on a thread pool, so their order differs from run to run and a replay
    # cannot be directed. They run one after the other, in the order the model gave.
    for module, cls in (("crewai.agents.agent_executor", "AgentExecutor"), ("crewai.agents.crew_agent_executor", "CrewAgentExecutor")):
        try:
            executor = getattr(importlib.import_module(module), cls)
        except Exception:
            continue
        if hasattr(executor, "_should_parallelize_native_tool_calls") and not getattr(executor._should_parallelize_native_tool_calls, MARK, False):
            serial = lambda self, tool_calls: False
            setattr(serial, MARK, True)
            executor._should_parallelize_native_tool_calls = serial
    return state


def _offer(name, source, args):
    """Offer one call to the tool world (blocks until it is let through): (fault, call id)."""
    state["calls"] += 1
    headers = {"x-geo-inprocess-framework": "%s/%s" % (FRAMEWORK, state["version"] or "unknown")}
    if source:
        headers["x-geo-inprocess-source"] = source
    _, h, body = _request("/runs/%s/tools/%s" % (state["run"], safe_name(name)), args, headers)
    return h.get("x-geo-inprocess-fault"), body.get("call")


def _finish(name, call, outcome, error, result, started, source, fault):
    try:
        _request("/__geo/inprocess/outcome", _outcome(name, call, outcome, error, result, started, source, fault, None, []), None, 30)
    except Exception as e:
        _say("could not report the outcome of %s: %s" % (name, e))


def install_strands():
    """Strands Agents: the framework's own hooks. `BeforeToolCallEvent` offers the call (a lost request cancels the tool
    with an error result) and `AfterToolCallEvent` reports it (a lost reply replaces the result with an error result
    after the tool ran). A provider is added to each `Agent` as it is built; parallel tool calls of one turn are
    offered together."""
    if not use_framework("strands", "strands-agents", "strands", TESTED_FRAMEWORKS["strands"]):
        return state
    try:
        events = importlib.import_module("strands.hooks")
        agent_cls = importlib.import_module("strands").Agent
    except Exception as e:
        state["active"], state["reason"] = False, "Strands could not be imported (%s)" % e
        return state
    pending = {}
    timeout = "The request timed out. Please try again."

    class Provider:
        def register_hooks(self, registry, **kw):
            registry.add_callback(events.BeforeToolCallEvent, self.before)
            registry.add_callback(events.AfterToolCallEvent, self.after)

        async def before(self, event):
            if not state["active"] or not state["run"]:
                return
            use = event.tool_use
            name, key = use.get("name"), use.get("toolUseId")
            source = source_of(name, getattr(event.selected_tool, "_tool_func", None))
            # Strands runs the tool calls of one turn at the same time. One call at a time is let through, as for the
            # other frameworks: the lock is held from here to the tool's `AfterToolCallEvent`.
            await asyncio.to_thread(_slock.acquire)
            try:
                fault, call = await asyncio.to_thread(_offer, name, source, snap(use.get("input") or {}))
            except (urllib.error.URLError, OSError, ConnectionError) as e:
                _slock.release()
                event.cancel_tool = "The connection was closed: %s" % e
                return
            except BaseException:
                _slock.release()
                raise
            if fault == "lost-request":
                _slock.release()
                event.cancel_tool = timeout
                return
            pending[key] = (call, fault, time.time(), source)

        async def after(self, event):
            key = event.tool_use.get("toolUseId")
            if key not in pending:
                return
            call, fault, started, source = pending.pop(key)
            try:
                res = event.result or {}
                failed = res.get("status") == "error" or event.exception is not None
                text = " ".join(c.get("text", "") for c in res.get("content", []) if isinstance(c, dict))
                err = ("%s" % (event.exception or text))[:300] if failed else None
                await asyncio.to_thread(
                    _finish, event.tool_use.get("name"), call, "raised" if failed else "returned", err, None if failed else res.get("content"), started, source, fault
                )
                if fault == "lost-reply":
                    event.result = {"toolUseId": key, "status": "error", "content": [{"text": timeout}]}
            finally:
                _slock.release()

    orig = agent_cls.__init__
    if not getattr(orig, MARK, False):

        @functools.wraps(orig)
        def __init__(self, *a, **k):
            k["hooks"] = list(k.get("hooks") or []) + [Provider()]
            orig(self, *a, **k)

        setattr(__init__, MARK, True)
        agent_cls.__init__ = __init__
    return state


def _method_hook(base_path, attrs, name_of, fn_of=None, failure=None, args_of=None):
    """The shape every method-level hook has: import `base_path` ("module:Class"), wrap `attrs` on its family."""
    mod, cls = base_path.split(":")
    base = getattr(importlib.import_module(mod), cls)

    def patch(c, attr):
        setattr(c, attr, wrap_method(c.__dict__[attr], name_of, fn_of, None, failure() if callable(failure) else failure, args_of))

    patch_family(base, attrs, patch)


def _begin(framework, package, module):
    return use_framework(framework, package, module, TESTED_FRAMEWORKS.get(framework, ()))


def install_llamaindex():
    """LlamaIndex agents (`FunctionAgent`, `ReActAgent`, `AgentWorkflow`): every tool runs through `call` or `acall`."""
    if not _begin("llamaindex", "llama-index-core", "llama_index.core"):
        return state
    _method_hook("llama_index.core.tools.types:AsyncBaseTool", ("call", "acall"), lambda t: t.metadata.get_name(), lambda t: getattr(t, "fn", None) or getattr(t, "async_fn", None))
    return state


def install_smolagents():
    """Hugging Face smolagents (`ToolCallingAgent`, `CodeAgent`): every tool runs through `Tool.__call__`, including
    when the code an agent writes calls it."""
    if not _begin("smolagents", "smolagents", "smolagents"):
        return state
    _method_hook("smolagents.tools:Tool", ("__call__",), lambda t: t.name, lambda t: getattr(t, "forward", None))
    # `ToolCallingAgent` runs the tool calls of one step on a thread pool, so their order differs from run to run and a
    # replay cannot be directed. One thread keeps the order the model gave (the project's own setting is kept).
    agent_cls = importlib.import_module("smolagents").ToolCallingAgent
    orig = agent_cls.__init__
    if not getattr(orig, MARK, False):

        @functools.wraps(orig)
        def __init__(self, *a, **k):
            if k.get("max_tool_threads") is None:
                k["max_tool_threads"] = 1
            orig(self, *a, **k)

        setattr(__init__, MARK, True)
        agent_cls.__init__ = __init__
    return state


def install_haystack():
    """Haystack agents (`Agent`, `ToolInvoker`): every `Tool` runs through `invoke` or `invoke_async`."""
    if not _begin("haystack", "haystack-ai", "haystack"):
        return state
    _method_hook("haystack.tools:Tool", ("invoke", "invoke_async"), lambda t: t.name, lambda t: getattr(t, "function", None))
    return state


def install_autogen():
    """Microsoft AutoGen (`AssistantAgent` and AG2's base in `autogen_core`): every tool runs through `run_json`."""
    if not _begin("autogen", "autogen-core", "autogen_core"):
        return state
    _method_hook("autogen_core.tools:BaseTool", ("run_json",), lambda t: t.name)
    return state


def install_agent_framework():
    """Microsoft Agent Framework: every `FunctionTool` runs through `invoke`. An exception follows the framework's own
    tool-error handling (`include_detailed_errors`)."""
    if not _begin("agent-framework", "agent-framework-core", "agent_framework"):
        return state
    _method_hook("agent_framework:FunctionTool", ("invoke",), lambda t: t.name, lambda t: getattr(t, "func", None))
    return state


def install_agno():
    """Agno agents: every function call runs through `FunctionCall.execute` or `aexecute`. A synthetic failure is
    Agno's own failed-execution result, as for a tool that raised."""
    if not _begin("agno", "agno", "agno"):
        return state
    result = importlib.import_module("agno.tools.function").FunctionExecutionResult
    _method_hook(
        "agno.tools.function:FunctionCall", ("execute", "aexecute"), lambda t: t.function.name, lambda t: getattr(t.function, "entrypoint", None),
        failure=lambda: (lambda self, exc: result(status="failure", error=str(exc))), args_of=lambda t: t.arguments,
    )
    return state


def install_claude_agent_sdk():
    """Claude Agent SDK (Python): the custom tools of its in-process MCP servers. The handler of each `SdkMcpTool` is
    offered first; the SDK's server turns an exception into the tool's error result for the model. Tools the Claude
    Code process runs itself (files, shell, web) are not in this process and are not observed."""
    if not _begin("claude-agent-sdk", "claude-agent-sdk", "claude_agent_sdk"):
        return state
    cls = importlib.import_module("claude_agent_sdk").SdkMcpTool
    orig = cls.__init__
    if not getattr(orig, MARK, False):

        @functools.wraps(orig)
        def __init__(self, *a, **k):
            orig(self, *a, **k)
            self.handler = wrap_function(self.handler, self.name)

        setattr(__init__, MARK, True)
        cls.__init__ = __init__
    return state


def wrap_function(fn, name, source=None):
    """Wrap a plain tool function (sync or async); a synthetic failure is raised from it."""
    if getattr(fn, MARK, False):
        return fn

    def parts(a, k):
        return source or source_of(name, fn), _named_args(fn, a, k)

    if inspect.iscoroutinefunction(fn):

        @functools.wraps(fn)
        async def wrapped(*a, **k):
            if _nested.get() or not state["active"] or not state["run"]:
                return await fn(*a, **k)
            src, args = parts(a, k)
            token = _nested.set(True)
            try:
                return await observed_call(name, src, lambda: fn(*a, **k), None, args, _async_raise)
            finally:
                _nested.reset(token)

    else:

        @functools.wraps(fn)
        def wrapped(*a, **k):
            if _nested.get() or not state["active"] or not state["run"]:
                return fn(*a, **k)
            src, args = parts(a, k)
            token = _nested.set(True)
            try:
                return observed_call_sync(name, src, lambda: fn(*a, **k), args, _raise)
            finally:
                _nested.reset(token)

    setattr(wrapped, MARK, True)
    return wrapped


async def _async_raise(exc):
    raise exc


def install_google_adk():
    """Google ADK: a plugin (the framework's own `before_tool_callback` / `after_tool_callback`) is added to every
    plugin manager. A lost request answers the tool call with an error result without running the tool; a lost reply
    replaces the result of a tool that ran. ADK agents' own callbacks still run."""
    if not _begin("google-adk", "google-adk", "google.adk"):
        return state
    try:
        base = importlib.import_module("google.adk.plugins.base_plugin").BasePlugin
        manager = importlib.import_module("google.adk.plugins.plugin_manager").PluginManager
    except Exception as e:
        state["active"], state["reason"] = False, "this version of Google ADK (%s) has no plugins, so its tools are not observed (%s)" % (state["version"], e)
        return state
    pending = {}
    timeout = "The request timed out. Please try again."

    class Geometer(base):
        def __init__(self):
            super().__init__(name="geometer_in_process")

        async def before_tool_callback(self, *, tool, tool_args, tool_context):
            if not state["active"] or not state["run"]:
                return None
            name = tool.name
            source = source_of(name, getattr(tool, "func", None))
            # ADK runs the function calls of one turn at the same time; one is let through at a time, the lock held
            # until the tool's result (or error) callback.
            await asyncio.to_thread(_slock.acquire)
            try:
                fault, call = await asyncio.to_thread(_offer, name, source, snap(tool_args))
            except (urllib.error.URLError, OSError, ConnectionError) as e:
                _slock.release()
                return {"error": "The connection was closed: %s" % e}
            except BaseException:
                _slock.release()
                raise
            if fault == "lost-request":
                _slock.release()
                return {"error": timeout}
            pending[getattr(tool_context, "function_call_id", None) or id(tool_args)] = (call, fault, time.time(), source)
            return None

        async def after_tool_callback(self, *, tool, tool_args, tool_context, result):
            key = getattr(tool_context, "function_call_id", None) or id(tool_args)
            if key not in pending:
                return None
            call, fault, started, source = pending.pop(key)
            try:
                failed = isinstance(result, dict) and "error" in result
                await asyncio.to_thread(_finish, tool.name, call, "raised" if failed else "returned", str(result)[:300] if failed else None, None if failed else result, started, source, fault)
            finally:
                _slock.release()
            return {"error": timeout} if fault == "lost-reply" else None

        async def on_tool_error_callback(self, *, tool, tool_args, tool_context, error):
            key = getattr(tool_context, "function_call_id", None) or id(tool_args)
            if key in pending:
                call, fault, started, source = pending.pop(key)
                try:
                    await asyncio.to_thread(_finish, tool.name, call, "raised", "%s: %s" % (type(error).__name__, str(error)[:300]), None, started, source, fault)
                finally:
                    _slock.release()
            return None

    orig = manager.__init__
    if not getattr(orig, MARK, False):

        @functools.wraps(orig)
        def __init__(self, plugins=None, *a, **k):
            orig(self, list(plugins or []) + [Geometer()], *a, **k)

        setattr(__init__, MARK, True)
        manager.__init__ = __init__
    return state


TESTED_FRAMEWORKS = {"langgraph": ("1.2.18",), "pydantic-ai": ("2.63.0",), "crewai": ("1.15.32",), "strands": ("1.62.0",), "google-adk": ("2.13.0",), "llamaindex": ("0.14.25",), "smolagents": ("1.26.0",), "agno": ("3.1.11",), "agent-framework": ("1.23.0",), "autogen": ("0.7.5",), "claude-agent-sdk": ("0.2.174",), "haystack": ("3.4.1",)}
