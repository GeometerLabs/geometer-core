CREATE TABLE stock (sku text PRIMARY KEY, units integer NOT NULL);
CREATE TABLE orders (id serial PRIMARY KEY, sku text NOT NULL REFERENCES stock(sku), qty integer NOT NULL);
INSERT INTO stock VALUES ('apple', 10), ('pear', 3);
