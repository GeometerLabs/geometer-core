-- backorder = true marks items that may legitimately go below zero (Q13).
CREATE TABLE stock (sku text PRIMARY KEY, units integer NOT NULL, backorder boolean NOT NULL DEFAULT false);
CREATE TABLE orders (id serial PRIMARY KEY, sku text NOT NULL REFERENCES stock(sku), qty integer NOT NULL);
INSERT INTO stock (sku, units) VALUES ('apple', 10), ('pear', 3);
INSERT INTO stock (sku, units, backorder) VALUES ('preorder', 1, true);
