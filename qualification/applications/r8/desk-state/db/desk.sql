-- Refund requests submitted through the web form, processed by the worker.
CREATE TABLE refund_jobs (
  id serial PRIMARY KEY,
  order_id text NOT NULL,
  amount text NOT NULL,
  refund_request text NOT NULL,
  customer text NOT NULL,
  status text NOT NULL DEFAULT 'queued',
  refund_id text
);
INSERT INTO refund_jobs (order_id, amount, refund_request, customer)
VALUES ('o-1', '30.00', 'rr-9', 'bob@customer.example');
