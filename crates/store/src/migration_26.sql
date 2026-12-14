-- An event upsert overrides OR IGNORE inside a trigger, so moving several
-- requests of one hour to another model key failed on the second request.
-- An explicit ON CONFLICT clause is kept.
DROP TRIGGER price_summary_edit;
CREATE TRIGGER price_summary_edit AFTER UPDATE OF price_source ON events
WHEN old.price_patch = new.price_patch
 AND (old.price_source IS 0, old.price_source IS 2)
     IS NOT (new.price_source IS 0, new.price_source IS 2)
BEGIN
    INSERT INTO read_dirty_hours
    SELECT new.ts_ms - ((new.ts_ms % 3600000 + 3600000) % 3600000), new.local_date, new.harness
    WHERE NOT EXISTS (SELECT 1 FROM read_pending WHERE event_row = old.rowid)
    ON CONFLICT DO NOTHING;
    INSERT INTO sync_dirty VALUES
        ('day', new.local_date, new.harness, new.model),
        ('hour', printf('%018d', new.ts_ms - ((new.ts_ms % 3600000 + 3600000) % 3600000)), new.harness, new.model),
        ('session', new.harness, new.session_id, '')
    ON CONFLICT DO NOTHING;
END;
-- A model id that ends in a speed was stored at the ordinary model's rate, as
-- listed, so no later price check finds it. Reprice those models once.
INSERT OR IGNORE INTO price_reprice_queue (harness, model)
SELECT DISTINCT harness, model FROM daily_rollups
WHERE model LIKE '%-fast%' OR model LIKE '%-ultrafast%' OR model LIKE '%-flex%'
   OR model LIKE '%-priority%' OR model LIKE '%-highspeed%' OR model LIKE '%-ultraspeed%';
