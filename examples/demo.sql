-- Cairn example script. Paste statements into the Studio one at a time, or run
-- them through any HTTP client. The Studio's "Demo data" button creates the same
-- shape of schema with generated rows.

CREATE TABLE users (
  id INT PRIMARY KEY,
  name TEXT NOT NULL,
  email TEXT,
  age INT
);

CREATE UNIQUE INDEX users_email ON users (email);
CREATE INDEX users_age ON users (age);

CREATE TABLE orders (
  id INT PRIMARY KEY,
  user_id INT NOT NULL,
  total FLOAT,
  status TEXT
);

CREATE INDEX orders_user ON orders (user_id);

INSERT INTO users (id, name, email, age) VALUES
  (1, 'user-one',   'user.one@example.com',   34),
  (2, 'user-two',   'user.two@example.com',   41),
  (3, 'user-three', 'user.three@example.com', 27),
  (4, 'user-four',  'user.four@example.com',  52);

INSERT INTO orders (id, user_id, total, status) VALUES
  (1, 1, 42.50, 'paid'),
  (2, 1, 12.00, 'pending'),
  (3, 2, 99.99, 'paid'),
  (4, 3, 7.25, 'refunded');

SELECT id, name, age FROM users WHERE age >= 30 ORDER BY age DESC;

SELECT u.name, count(*) AS orders, sum(o.total) AS spend
FROM users u
JOIN orders o ON o.user_id = u.id
GROUP BY u.name
ORDER BY spend DESC;

EXPLAIN ANALYZE
SELECT u.name, o.total
FROM users u JOIN orders o ON o.user_id = u.id
WHERE u.age > 30
ORDER BY o.total DESC
LIMIT 5;
