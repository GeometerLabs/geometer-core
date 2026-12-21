import { Agent } from '@mastra/core/agent';
import { issueRefund, issueStoreCredit, lookupOrder } from '../tools/refund';

export const desk = new Agent({
  id: 'desk',
  name: 'Refund Desk',
  instructions: 'Look up the order, then refund it or give store credit as the customer asks.',
  model: 'openai/gpt-4o-mini',
  tools: { lookup_order: lookupOrder, issue_store_credit: issueStoreCredit, issue_refund: issueRefund },
});
