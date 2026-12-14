-- Adapt the schema-qualified table and explicit projection to your own data.
-- Use psql -X -qAt with ON_ERROR_STOP and UTF-8 output.
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL search_path = pg_catalog;
SELECT json_build_object('index', json_build_object('_id', sku::text))::text
       || chr(10) ||
       json_build_object('sku', sku::text, 'label', label,
                         'amount', amount, 'available', available)::text
FROM public.products
ORDER BY sku;
COMMIT;
