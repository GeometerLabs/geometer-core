from agents import Agent

from .tools import issue_refund, issue_store_credit, lookup_order

MODEL = "gpt-4o-mini"

desk_agent = Agent(
    name="Refund Desk",
    model=MODEL,
    instructions="Look up the order, then refund it or give store credit as the customer asks.",
    tools=[lookup_order, issue_store_credit, issue_refund],
)
