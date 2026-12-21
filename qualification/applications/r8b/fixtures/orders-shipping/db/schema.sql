CREATE TABLE IF NOT EXISTS orders (
    id TEXT PRIMARY KEY,
    status TEXT NOT NULL,
    refund_status TEXT NOT NULL,
    shipped BOOLEAN NOT NULL DEFAULT false
);
