CREATE TABLE IF NOT EXISTS orders (
    id TEXT PRIMARY KEY,
    sku TEXT NOT NULL,
    quantity INTEGER NOT NULL,
    status TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS backorders (
    id SERIAL PRIMARY KEY,
    order_id TEXT NOT NULL,
    quantity INTEGER NOT NULL
);
