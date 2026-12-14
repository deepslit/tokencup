-- Keep a small provenance summary for reconciliation. B96 databases only
-- know the total in price_seen. Verify still-estimated keys with missing
-- counts through the existing model queue instead of scanning events here.
CREATE TABLE price_seen_estimates (
    harness TEXT NOT NULL,
    model TEXT NOT NULL,
    price_from TEXT NOT NULL,
    requests INTEGER NOT NULL,
    PRIMARY KEY (harness, model, price_from)
) STRICT, WITHOUT ROWID;

CREATE TRIGGER price_seen_estimate_insert AFTER INSERT ON events
WHEN new.price_source = 2 AND new.price_from IS NOT NULL BEGIN
    INSERT INTO price_seen_estimates VALUES (new.harness, new.model, new.price_from, 1)
    ON CONFLICT DO UPDATE SET requests = requests + 1;
END;

CREATE TRIGGER price_seen_estimate_delete AFTER DELETE ON events
WHEN old.price_source = 2 AND old.price_from IS NOT NULL BEGIN
    UPDATE price_seen_estimates SET requests = requests - 1
    WHERE (harness, model, price_from) = (old.harness, old.model, old.price_from);
    DELETE FROM price_seen_estimates
    WHERE (harness, model, price_from) = (old.harness, old.model, old.price_from) AND requests = 0;
END;

CREATE TRIGGER price_seen_estimate_edit AFTER UPDATE OF harness, model, price_source, price_from ON events
WHEN old.price_patch = new.price_patch AND (old.price_source IS 2 OR new.price_source IS 2)
 AND (old.harness, old.model, old.price_source, old.price_from)
  IS NOT (new.harness, new.model, new.price_source, new.price_from) BEGIN
    UPDATE price_seen_estimates SET requests = requests - 1
    WHERE old.price_source = 2 AND (harness, model, price_from) = (old.harness, old.model, old.price_from);
    DELETE FROM price_seen_estimates
    WHERE old.price_source = 2 AND (harness, model, price_from) = (old.harness, old.model, old.price_from)
      AND requests = 0;
    INSERT INTO price_seen_estimates
    SELECT new.harness, new.model, new.price_from, 1 WHERE new.price_source = 2 AND new.price_from IS NOT NULL
    ON CONFLICT DO UPDATE SET requests = requests + 1;
END;
