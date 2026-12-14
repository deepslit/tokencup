CREATE TABLE plan_history (
    harness TEXT NOT NULL,
    account_key TEXT NOT NULL,
    at_ms INTEGER NOT NULL,
    vendor TEXT NOT NULL,
    from_plan TEXT,
    to_plan TEXT NOT NULL,
    source INTEGER NOT NULL,
    PRIMARY KEY (harness, account_key, at_ms)
) WITHOUT ROWID;

-- A new random value on each revision also distinguishes newly created databases.
INSERT INTO kv (key, value) VALUES ('subscription:plan-version', json_quote(lower(hex(randomblob(16)))));
