ALTER TABLE quota_share_windows ADD COLUMN revision INTEGER NOT NULL DEFAULT 0;

-- Interval edits and their allocation edits commit in the same transaction.
CREATE TRIGGER quota_share_interval_insert AFTER INSERT ON quota_share_intervals BEGIN
    UPDATE quota_share_windows SET revision=random() WHERE id=NEW.window_id;
END;
CREATE TRIGGER quota_share_interval_update AFTER UPDATE ON quota_share_intervals BEGIN
    UPDATE quota_share_windows SET revision=random() WHERE id=NEW.window_id;
END;

-- Reads target one pool at a time and use the full-hour rollups between edges.
CREATE INDEX quota_share_pool_range ON quota_share_allocations(pool, ts_ms);
CREATE INDEX quota_share_pool_hours ON quota_share_hours(pool, ts_ms);
CREATE TRIGGER quota_share_interval_delete AFTER DELETE ON quota_share_intervals BEGIN
    UPDATE quota_share_windows SET revision=random() WHERE id=OLD.window_id;
END;
