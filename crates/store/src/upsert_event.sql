INSERT INTO events (id, harness, session_id, cwd, git_branch, model, ts_ms,
                    input, output, cache_read, cache_write, cache_write_1h, reasoning,
                    cost_usd, latency_ms, ttft_ms, timing_estimated, tool_calls, tool_names,
                    is_error, is_subagent, local_date, local_hour, weekday, cache_savings_usd, priced, project_id, imported, capture_observed, error_kind, effort, price_source, price_from)
VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
ON CONFLICT (id) DO UPDATE SET harness = excluded.harness, session_id = excluded.session_id,
    cwd = excluded.cwd, project_id = excluded.project_id, git_branch = excluded.git_branch, model = excluded.model,
    ts_ms = excluded.ts_ms, input = excluded.input, output = excluded.output,
    cache_read = excluded.cache_read, cache_write = excluded.cache_write,
    cache_write_1h = excluded.cache_write_1h, reasoning = excluded.reasoning,
    cost_usd = excluded.cost_usd, latency_ms = excluded.latency_ms, ttft_ms = excluded.ttft_ms,
    timing_estimated = excluded.timing_estimated, tool_calls = excluded.tool_calls,
    tool_names = excluded.tool_names, is_error = excluded.is_error, is_subagent = excluded.is_subagent,
    local_date = excluded.local_date, local_hour = excluded.local_hour, weekday = excluded.weekday,
    cache_savings_usd = excluded.cache_savings_usd, priced = excluded.priced, imported = excluded.imported,
    capture_observed = COALESCE(excluded.capture_observed, events.capture_observed),
    error_kind = CASE WHEN excluded.capture_observed THEN excluded.error_kind
                      WHEN excluded.is_error THEN events.error_kind END,
    price_source = excluded.price_source, price_from = excluded.price_from,
    effort = COALESCE(excluded.effort, events.effort);
