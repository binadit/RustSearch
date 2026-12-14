-- Optional standalone fixture. Install once in a new database with ON_ERROR_STOP.
BEGIN;
CREATE SCHEMA rs_feed;

CREATE TABLE rs_feed.products (
    sku text PRIMARY KEY CHECK (sku COLLATE "C" ~ '^[A-Za-z0-9][A-Za-z0-9._:-]*$' AND octet_length(sku) <= 512),
    label text,
    amount bigint NOT NULL,
    available boolean NOT NULL
);

-- A key's clock survives deletion and ID reuse. Never reset it.
CREATE TABLE rs_feed.clock (
    sku text PRIMARY KEY,
    issued bigint NOT NULL,
    acknowledged bigint NOT NULL DEFAULT 0,
    CHECK (acknowledged BETWEEN 0 AND issued)
);
CREATE INDEX pending ON rs_feed.clock (sku) WHERE acknowledged < issued;
CREATE TABLE rs_feed.events (
    ticket bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    sku text NOT NULL REFERENCES rs_feed.clock,
    version bigint NOT NULL CHECK (version > 0),
    payload jsonb CHECK (octet_length(payload::text) <= 32768),
    UNIQUE (sku, version)
);
CREATE TABLE rs_feed.destination (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    port integer NOT NULL,
    target text NOT NULL,
    marker text NOT NULL DEFAULT replace(gen_random_uuid()::text || gen_random_uuid()::text, '-', ''),
    ready boolean NOT NULL DEFAULT false
);

CREATE FUNCTION rs_feed.capture() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
DECLARE
    key_id text;
    revision bigint;
BEGIN
    IF TG_OP = 'TRUNCATE' THEN
        RAISE EXCEPTION 'Use a tracked delete';
    END IF;
    IF TG_OP = 'UPDATE' AND NEW.sku IS DISTINCT FROM OLD.sku THEN
        RAISE EXCEPTION 'Use delete and insert to change a SKU';
    END IF;
    key_id := CASE WHEN TG_OP = 'DELETE' THEN OLD.sku ELSE NEW.sku END;
    INSERT INTO rs_feed.clock AS c(sku, issued) VALUES (key_id, 1)
      ON CONFLICT (sku) DO UPDATE SET issued = c.issued + 1
      RETURNING issued INTO revision;
    INSERT INTO rs_feed.events(sku, version, payload)
      VALUES (key_id, revision, CASE WHEN TG_OP <> 'DELETE' THEN
        jsonb_build_object('sku',NEW.sku,'label',NEW.label,'amount',NEW.amount,'available',NEW.available)
      END);
    RETURN NULL;
END;
$$;
CREATE TRIGGER product_event AFTER INSERT OR UPDATE OR DELETE ON rs_feed.products
  FOR EACH ROW EXECUTE FUNCTION rs_feed.capture();
CREATE TRIGGER no_truncate BEFORE TRUNCATE ON rs_feed.products
  FOR EACH STATEMENT EXECUTE FUNCTION rs_feed.capture();
COMMIT;
