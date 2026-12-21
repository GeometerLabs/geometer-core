import express from "express";
import pg from "pg";
import { z } from "zod";

const pool = new pg.Pool({ connectionString: process.env.DATABASE_URL });
const app = express();
app.use(express.json());

const IN_STOCK_PER_LINE = 5;
const BOX: Record<string, { perBox: number }> = { BOOK: { perBox: 5 }, MUG: { perBox: 4 } };

const CreateOrder = z.object({
  id: z.string().min(1),
  sku: z.enum(["BOOK", "MUG", "LAMP"]),
  quantity: z.number().int().min(1).max(10),
});

app.post("/orders", async (req, res) => {
  const parsed = CreateOrder.safeParse(req.body);
  if (!parsed.success) {
    res.status(400).json({ error: parsed.error.issues.map((i) => `${i.path.join(".")}: ${i.message}`) });
    return;
  }
  const { id, sku, quantity } = parsed.data;
  try {
    await pool.query("INSERT INTO orders (id, sku, quantity, status) VALUES ($1, $2, $3, 'placed')", [id, sku, quantity]);
    if (quantity > IN_STOCK_PER_LINE) {
      await pool.query("INSERT INTO backorders (order_id, quantity) VALUES ($1, $2)", [id, quantity - IN_STOCK_PER_LINE]);
    }
    const boxes = quantity >= 3 ? Math.ceil(quantity / BOX[sku]!.perBox) : 0;
    res.status(201).json({ id, boxes });
  } catch (err) {
    res.status(500).json({ error: String(err) });
  }
});

app.post("/orders/:id/cancel", async (req, res) => {
  const result = await pool.query("UPDATE orders SET status = 'cancelled' WHERE id = $1", [req.params.id]);
  if (result.rowCount === 0) {
    res.status(404).json({ error: "no such order" });
    return;
  }
  res.status(200).json({ id: req.params.id, status: "cancelled" });
});

const port = Number(process.env.PORT ?? 3000);
export const server = app.listen(port);
export { app, pool };
