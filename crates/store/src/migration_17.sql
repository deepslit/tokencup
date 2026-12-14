CREATE TABLE IF NOT EXISTS quota_share_pools (
    id TEXT PRIMARY KEY NOT NULL,
    subscription TEXT NOT NULL,
    kind TEXT NOT NULL,
    metadata TEXT NOT NULL,
    state TEXT NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS quota_share_windows (
    id INTEGER PRIMARY KEY,
    pool TEXT NOT NULL REFERENCES quota_share_pools(id),
    from_ms INTEGER NOT NULL,
    to_ms INTEGER,
    observed_sum REAL NOT NULL DEFAULT 0,
    accounted_sum REAL NOT NULL DEFAULT 0,
    reconciled INTEGER NOT NULL DEFAULT 1
) STRICT;
CREATE INDEX IF NOT EXISTS quota_share_pool_windows ON quota_share_windows(pool, id);

CREATE TABLE IF NOT EXISTS quota_share_intervals (
    id INTEGER PRIMARY KEY,
    window_id INTEGER NOT NULL REFERENCES quota_share_windows(id),
    from_ms INTEGER NOT NULL,
    through_ms INTEGER NOT NULL,
    observed REAL,
    estimated INTEGER NOT NULL,
    percent REAL NOT NULL,
    other REAL NOT NULL,
    peer_percent REAL NOT NULL,
    costs TEXT NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS quota_share_window_intervals ON quota_share_intervals(window_id, id);
CREATE INDEX IF NOT EXISTS quota_share_interval_time ON quota_share_intervals(through_ms);

CREATE TABLE IF NOT EXISTS quota_share_allocations (
    interval_id INTEGER NOT NULL REFERENCES quota_share_intervals(id),
    event_id TEXT NOT NULL,
    pool TEXT NOT NULL,
    kind TEXT NOT NULL,
    ts_ms INTEGER NOT NULL,
    harness TEXT NOT NULL,
    model TEXT NOT NULL,
    project TEXT,
    session TEXT NOT NULL,
    day TEXT NOT NULL,
    hour_ms INTEGER NOT NULL,
    cost REAL NOT NULL,
    percent REAL NOT NULL,
    estimated INTEGER NOT NULL,
    PRIMARY KEY (interval_id, event_id)
) STRICT;
CREATE INDEX IF NOT EXISTS quota_share_range ON quota_share_allocations(kind, ts_ms);

-- Full hours are summed from these rows. The two partial edges still use the
-- exact event timestamps, including ranges that fall within a single hour.
CREATE TABLE IF NOT EXISTS quota_share_hours (
    kind TEXT NOT NULL,
    ts_ms INTEGER NOT NULL,
    pool TEXT NOT NULL,
    session TEXT NOT NULL,
    project TEXT NOT NULL,
    model TEXT NOT NULL,
    day TEXT NOT NULL,
    hour_ms INTEGER NOT NULL,
    harness TEXT NOT NULL,
    percent REAL NOT NULL,
    estimated INTEGER NOT NULL,
    requests INTEGER NOT NULL,
    PRIMARY KEY (kind, ts_ms, pool, session, project, model, day, hour_ms, harness)
) STRICT, WITHOUT ROWID;
