INSERT OR IGNORE INTO history_pruned_messages (event_id)
SELECT id FROM events WHERE ts_ms < ?1 AND imported = 0 AND harness = 'claude' AND substr(id, 1, 7) = 'claude:';

INSERT INTO history_pruned_usage
SELECT harness, model, ts_ms - ((ts_ms % 900000 + 900000) % 900000), local_date,
       SUM(input), SUM(output), SUM(cache_read), SUM(cache_write), SUM(cache_write_1h), SUM(reasoning)
FROM events WHERE ts_ms < ?1 AND imported = 0
GROUP BY 1, 2, 3, 4
ON CONFLICT DO UPDATE SET
  input = input + excluded.input, output = output + excluded.output,
  cache_read = cache_read + excluded.cache_read, cache_write = cache_write + excluded.cache_write,
  cache_write_1h = cache_write_1h + excluded.cache_write_1h, reasoning = reasoning + excluded.reasoning;
