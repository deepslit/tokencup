CREATE TABLE quota_rate_closed_windows (
    pool TEXT NOT NULL,
    end_ms INTEGER NOT NULL,
    start_ms INTEGER NOT NULL,
    used REAL NOT NULL,
    PRIMARY KEY (pool, end_ms),
    CHECK (start_ms < end_ms)
) STRICT, WITHOUT ROWID;

-- Old fits used inferred peer accounts. Hide them until the paced replay
-- publishes rates and closed windows under the new attribution rules.
UPDATE quota_rate_pools SET state = json_set(state, '$.fits', json('{}'));
