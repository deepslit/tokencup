ALTER TABLE sessions ADD COLUMN busy_ms INTEGER;
ALTER TABLE sessions ADD COLUMN awaiting_user_ms INTEGER;

CREATE INDEX sessions_last_active ON sessions (last_active_ms);
