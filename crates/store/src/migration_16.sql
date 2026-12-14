CREATE INDEX IF NOT EXISTS quota_snapshot_time ON quota_snapshots (fetched_ms);
CREATE INDEX IF NOT EXISTS quota_success_time ON quota_snapshots
    (harness, account_key, (payload ->> '$.providerId' IS NOT NULL), fetched_ms)
    WHERE json_valid(payload) AND payload ->> '$.error' IS NULL;

-- Keep one observation per key when a fetch repeats the last history point.
CREATE TABLE IF NOT EXISTS quota_repeat_heads (
    harness TEXT NOT NULL,
    account_key TEXT NOT NULL,
    fetched_ms INTEGER NOT NULL,
    success_ms INTEGER,
    payload TEXT NOT NULL,
    PRIMARY KEY (harness, account_key)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS quota_repeat_time ON quota_repeat_heads (fetched_ms);

CREATE TABLE IF NOT EXISTS quota_merge_pairs (
    vendor TEXT NOT NULL,
    left_harness TEXT NOT NULL,
    left_key TEXT NOT NULL,
    right_harness TEXT NOT NULL,
    right_key TEXT NOT NULL,
    left_ms INTEGER NOT NULL,
    right_ms INTEGER NOT NULL,
    streak INTEGER NOT NULL,
    state INTEGER NOT NULL,
    PRIMARY KEY (vendor, left_harness, left_key, right_harness, right_key)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS quota_merge_active ON quota_merge_pairs(state) WHERE state <> 0;
