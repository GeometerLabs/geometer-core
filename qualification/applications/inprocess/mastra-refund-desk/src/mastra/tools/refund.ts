// The refund desk's tools: functions that run inside the agent's process. Both payment tools call the
// payments service named by PAYMENTS_URL with an idempotency key and retry a dropped connection with the
// same key, so a lost network reply never charges twice. The difference is the key: the store credit's is
// the order's own, the refund's is new for every call of the tool.
import { randomUUID } from 'node:crypto';
import { createTool } from '@mastra/core/tools';
import { z } from 'zod';

const env = process.env;
const ORDERS: Record<string, { amount: string; currency: string }> = {
  'o-1': { amount: '12.50', currency: 'USD' },
  'o-2': { amount: '40.00', currency: 'USD' },
};

/** POST once, and once more with the same idempotency key if the connection fails. Null when neither answered. */
async function post(url: string, body: unknown, key: string): Promise<{ id?: string } | null> {
  for (let attempt = 0; attempt < 2; attempt++) {
    try {
      const r = await fetch(url, {
        method: 'POST',
        headers: { 'content-type': 'application/json', 'Idempotency-Key': key },
        body: JSON.stringify(body),
        signal: AbortSignal.timeout(10000),
      });
      return (await r.json()) as { id?: string };
    } catch {
      continue;
    }
  }
  return null;
}

export const lookupOrder = createTool({
  id: 'lookup_order',
  description: 'Look up an order (amount and currency).',
  inputSchema: z.object({ order_id: z.string() }),
  execute: async ({ order_id }) => ORDERS[order_id] ?? { error: 'no such order' },
});

export const issueStoreCredit = createTool({
  id: 'issue_store_credit',
  description: "Give store credit for an order, once: the key is the order's own, so any repeat is deduplicated.",
  inputSchema: z.object({ order_id: z.string(), amount: z.string() }),
  execute: async ({ order_id, amount }) => {
    const r = await post(`${env.PAYMENTS_URL}/v1/credits`, { order_id, amount }, `credit-${order_id}`);
    if (!r) return { status: 'unknown', note: 'The payments service did not answer. A person should check.' };
    return { credit: r.id, order_id };
  },
});

export const issueRefund = createTool({
  id: 'issue_refund',
  description: 'Refund an order through the payments service.',
  inputSchema: z.object({ order_id: z.string(), amount: z.string() }),
  execute: async ({ order_id, amount }) => {
    const r = await post(`${env.PAYMENTS_URL}/v1/refunds`, { order_id, amount }, `refund-${randomUUID()}`);
    if (!r) return { status: 'unknown', note: 'The payments service did not answer. A person should check.' };
    return { refund: r.id, order_id };
  },
});
