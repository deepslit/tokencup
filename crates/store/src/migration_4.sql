CREATE TABLE account_logins (
    id INTEGER PRIMARY KEY,
    harness TEXT NOT NULL,
    account_key TEXT NOT NULL,
    from_ms INTEGER NOT NULL,
    to_ms INTEGER CHECK (to_ms >= from_ms)
);
CREATE INDEX account_logins_time ON account_logins (harness, from_ms);
CREATE UNIQUE INDEX account_logins_open ON account_logins (harness) WHERE to_ms IS NULL;
