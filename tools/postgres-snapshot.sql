-- Optional extension to the isolated rs_feed fixture. Load once after
-- postgres-outbox.sql. Never modify or disable the product triggers.
BEGIN;
CREATE TABLE rs_feed.snapshot_run (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    identity_id uuid NOT NULL UNIQUE
);
CREATE TABLE rs_feed.snapshot_rows (
    sku text PRIMARY KEY,
    payload jsonb NOT NULL CHECK (octet_length(payload::text) <= 32768)
);

-- Capture once, including across a lost COMMIT response. The run identity
-- persists even when the final batch empties the staging table.
CREATE FUNCTION rs_feed.capture_snapshot(expected uuid) RETURNS bigint
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
DECLARE
    captured bigint;
BEGIN
    INSERT INTO rs_feed.snapshot_run(identity_id) VALUES(expected)
      ON CONFLICT (singleton) DO NOTHING;
    IF NOT FOUND THEN
        IF NOT EXISTS (SELECT FROM rs_feed.snapshot_run WHERE identity_id = expected) THEN
            RAISE EXCEPTION 'snapshot identity mismatch';
        END IF;
        RETURN 0;
    END IF;
    -- Products and clocks are observed at the same MVCC statement snapshot.
    -- A visible clock already has its own complete, durable event history.
    INSERT INTO rs_feed.snapshot_rows(sku,payload)
      SELECT p.sku, to_jsonb(p) FROM rs_feed.products p
      WHERE NOT EXISTS (SELECT FROM rs_feed.clock c WHERE c.sku = p.sku);
    GET DIAGNOSTICS captured = ROW_COUNT;
    RETURN captured;
END;
$$;

-- One call per transaction. A rollback restores all candidates, clocks and
-- events. The row lock serializes backfill batches without locking products.
CREATE FUNCTION rs_feed.backfill_snapshot(expected uuid) RETURNS integer
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
DECLARE
    consumed integer;
BEGIN
    PERFORM 1 FROM rs_feed.snapshot_run WHERE identity_id = expected FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'snapshot identity mismatch';
    END IF;
    WITH batch AS (
        DELETE FROM rs_feed.snapshot_rows
        WHERE sku IN (SELECT sku FROM rs_feed.snapshot_rows ORDER BY sku LIMIT 32)
        RETURNING sku,payload
    ), claimed AS (
        -- A concurrent trigger may have already claimed the key, even for
        -- a delete. Wait for its transaction and never supersede that clock.
        INSERT INTO rs_feed.clock(sku,issued)
          SELECT sku,1 FROM batch ORDER BY sku ON CONFLICT (sku) DO NOTHING
          RETURNING sku
    ), queued AS (
        INSERT INTO rs_feed.events(sku,version,payload)
          SELECT b.sku,1,b.payload FROM batch b JOIN claimed USING (sku)
    )
    SELECT count(*) INTO consumed FROM batch;
    RETURN consumed;
END;
$$;
COMMIT;
