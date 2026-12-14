-- Run with mysql --batch --raw --skip-column-names --quick --default-character-set=utf8mb4.
-- Requires an InnoDB table and a unique, non-null text SKU.
SET TRANSACTION ISOLATION LEVEL REPEATABLE READ;
START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY;
SELECT CONCAT(
  JSON_OBJECT('index', JSON_OBJECT('_id', sku)),
  CHAR(10),
  JSON_OBJECT(
    'sku', sku,
    'label', label,
    'amount', amount,
    'available', CAST(CASE available WHEN 1 THEN 'true' WHEN 0 THEN 'false' ELSE 'invalid' END AS JSON)
  )
)
FROM products
ORDER BY sku;
COMMIT;
