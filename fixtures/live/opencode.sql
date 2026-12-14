INSERT INTO session (id, title, directory, time_created, time_updated)
VALUES ('fixture-open', 'Synthetic OpenCode fixture', NULL, 1000, 6000);
INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES
('u1', 'fixture-open', 1000, 1000, '{"role":"user"}'),
('a1', 'fixture-open', 1100, 2000, '{"role":"assistant","modelID":"fixture","finish":"stop","tokens":{"output":4},"time":{"created":1100,"completed":2000}}'),
('u2', 'fixture-open', 3000, 3000, '{"role":"user"}'),
('a2', 'fixture-open', 3100, 6000, '{"role":"assistant","modelID":"fixture","finish":"stop","tokens":{"output":4},"time":{"created":3100,"completed":6000}}');
