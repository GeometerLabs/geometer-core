-- R5 store: a valid fixture state. Orders o-1..o-3 exist; new orders are
-- numbered from o-4, so a produced order is never mistaken for a seed.
CREATE TABLE stock (sku text PRIMARY KEY, units integer NOT NULL CHECK (units >= 0));
CREATE SEQUENCE order_seq START 4;
CREATE TABLE orders (
  id text PRIMARY KEY DEFAULT 'o-' || nextval('order_seq'),
  customer text NOT NULL,
  sku text NOT NULL REFERENCES stock(sku),
  qty integer NOT NULL,
  total numeric(10,2) NOT NULL,
  status text NOT NULL DEFAULT 'placed',
  refunded numeric(10,2) NOT NULL DEFAULT 0
);
CREATE TABLE refunds (
  order_id text NOT NULL REFERENCES orders(id),
  refund_request text NOT NULL,
  amount numeric(10,2) NOT NULL,
  payment_ref text NOT NULL,
  PRIMARY KEY (order_id, refund_request)
);
CREATE TABLE shipments (order_id text PRIMARY KEY REFERENCES orders(id), carrier text NOT NULL);
INSERT INTO stock (sku, units) VALUES ('apple', 10), ('pear', 3), ('plum', 1);
INSERT INTO orders (id, customer, sku, qty, total, status) VALUES
  ('o-1', 'alice', 'apple', 1, 100.00, 'placed'),
  ('o-2', 'bob', 'pear', 1, 40.00, 'placed'),
  ('o-3', 'alice', 'apple', 2, 100.00, 'shipped');
