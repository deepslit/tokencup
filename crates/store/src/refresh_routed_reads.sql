DELETE FROM read_hour_usage WHERE local_date IN (SELECT local_date FROM read_dirty_days);
DELETE FROM read_hour_tools WHERE local_date IN (SELECT local_date FROM read_dirty_days);
DELETE FROM read_timing_chunks WHERE local_date IN (SELECT local_date FROM read_dirty_days);
DELETE FROM read_session_hours WHERE local_date IN (SELECT local_date FROM read_dirty_days);
DELETE FROM read_hour_usage_routes WHERE local_date IN (SELECT local_date FROM read_dirty_days);
DELETE FROM read_hour_tools_routes WHERE local_date IN (SELECT local_date FROM read_dirty_days);
DELETE FROM read_timing_chunks_routes WHERE local_date IN (SELECT local_date FROM read_dirty_days);
DELETE FROM read_session_hours_routes WHERE local_date IN (SELECT local_date FROM read_dirty_days);
DELETE FROM read_hour_usage WHERE (hour_ms, local_date, harness) IN (SELECT hour_ms, local_date, harness FROM read_dirty_hours);
DELETE FROM read_hour_tools WHERE (hour_ms, local_date, harness) IN (SELECT hour_ms, local_date, harness FROM read_dirty_hours);
DELETE FROM read_timing_chunks WHERE (hour_ms, local_date, harness) IN (SELECT hour_ms, local_date, harness FROM read_dirty_hours);
DELETE FROM read_session_hours WHERE (hour_ms, local_date, harness) IN (SELECT hour_ms, local_date, harness FROM read_dirty_hours);
DELETE FROM read_hour_usage_routes WHERE (hour_ms, local_date, harness) IN (SELECT hour_ms, local_date, harness FROM read_dirty_hours);
DELETE FROM read_hour_tools_routes WHERE (hour_ms, local_date, harness) IN (SELECT hour_ms, local_date, harness FROM read_dirty_hours);
DELETE FROM read_timing_chunks_routes WHERE (hour_ms, local_date, harness) IN (SELECT hour_ms, local_date, harness FROM read_dirty_hours);
DELETE FROM read_session_hours_routes WHERE (hour_ms, local_date, harness) IN (SELECT hour_ms, local_date, harness FROM read_dirty_hours);

INSERT INTO read_hour_usage_routes
SELECT hour_ms, local_date, harness, project_key, model, weekday, local_hour,
       MIN(ts_ms), MAX(ts_ms), COUNT(*), SUM(is_error), SUM(input), SUM(output),
       SUM(cache_read), SUM(cache_write), SUM(cache_write_1h), SUM(reasoning),
       COALESCE(SUM(cost_usd), 0.0), SUM(cache_savings_usd),
       CAST(TOTAL(latency_ms) AS INTEGER), route,
       TOTAL(CASE WHEN price_source = 2 THEN cost_usd END),
       SUM(price_source IS 0), SUM(price_source IS 2)
FROM routed_changed_events
GROUP BY hour_ms, local_date, harness, project_key, model, weekday, local_hour, route
ON CONFLICT DO UPDATE SET
    first_ms = MIN(first_ms, excluded.first_ms), last_ms = MAX(last_ms, excluded.last_ms),
    requests = requests + excluded.requests, errors = errors + excluded.errors,
    input = input + excluded.input, output = output + excluded.output,
    cache_read = cache_read + excluded.cache_read, cache_write = cache_write + excluded.cache_write,
    cache_write_1h = cache_write_1h + excluded.cache_write_1h,
    reasoning = reasoning + excluded.reasoning, cost_usd = cost_usd + excluded.cost_usd,
    cache_savings_usd = cache_savings_usd + excluded.cache_savings_usd,
    duration_ms = CAST(duration_ms + excluded.duration_ms AS INTEGER),
    estimated_cost_usd = estimated_cost_usd + excluded.estimated_cost_usd,
    unpriced_requests = unpriced_requests + excluded.unpriced_requests,
    estimated_requests = estimated_requests + excluded.estimated_requests;

INSERT INTO read_hour_tools_routes
SELECT hour_ms, local_date, harness, project_key, model, tool.value, COUNT(*), route
FROM routed_changed_events CROSS JOIN json_each(tool_names) tool
WHERE tool.type = 'text'
GROUP BY hour_ms, local_date, harness, project_key, model, tool.value, route
ON CONFLICT DO UPDATE SET requests = requests + excluded.requests;

INSERT INTO read_timing_chunks_routes (hour_ms, local_date, harness, project_id, model, samples, route)
SELECT hour_ms, local_date, harness, project_id, model,
       tokencup_timings(ttft_ms, latency_ms, output, timing_estimated), route
FROM routed_changed_events
WHERE ttft_ms IS NOT NULL OR latency_ms IS NOT NULL
GROUP BY hour_ms, local_date, harness, project_id, model, route;

INSERT INTO read_session_hours_routes (
    harness, session_id, hour_ms, local_date, project_key, model,
    first_ms, last_ms, first_event, requests, tool_calls,
    cost_usd, input, output, cache_read, cache_write, cache_write_1h, reasoning,
    route, estimated_cost_usd, unpriced_requests, estimated_requests, efforts
)
SELECT harness, session_id, hour_ms, local_date, project_key, model,
       MIN(ts_ms), MAX(ts_ms), MIN(tokencup_event_order(ts_ms, rowid)), COUNT(*), SUM(tool_calls),
       COALESCE(SUM(cost_usd), 0.0), SUM(input), SUM(output), SUM(cache_read),
       SUM(cache_write), SUM(cache_write_1h), SUM(reasoning), route,
       TOTAL(CASE WHEN price_source = 2 THEN cost_usd END),
       SUM(COALESCE(price_source, priced) = 0), SUM(price_source IS 2),
       tokencup_agg_efforts(effort)
FROM routed_changed_events
GROUP BY harness, session_id, hour_ms, local_date, project_key, model, route
ON CONFLICT DO UPDATE SET
    first_ms = MIN(first_ms, excluded.first_ms), last_ms = MAX(last_ms, excluded.last_ms),
    first_event = MIN(first_event, excluded.first_event),
    requests = requests + excluded.requests, tool_calls = tool_calls + excluded.tool_calls,
    cost_usd = cost_usd + excluded.cost_usd, input = input + excluded.input, output = output + excluded.output,
    cache_read = cache_read + excluded.cache_read, cache_write = cache_write + excluded.cache_write,
    cache_write_1h = cache_write_1h + excluded.cache_write_1h, reasoning = reasoning + excluded.reasoning,
    estimated_cost_usd = estimated_cost_usd + excluded.estimated_cost_usd,
    unpriced_requests = unpriced_requests + excluded.unpriced_requests,
    estimated_requests = estimated_requests + excluded.estimated_requests,
    efforts = CASE
        WHEN read_session_hours_routes.efforts IS NULL OR excluded.efforts IS NULL THEN NULL
        ELSE COALESCE(tokencup_merge_efforts(read_session_hours_routes.efforts, excluded.efforts), '')
    END;

DELETE FROM read_hour_error_kinds WHERE local_date IN (SELECT local_date FROM read_dirty_days);
DELETE FROM read_hour_error_kinds WHERE (hour_ms, local_date, harness) IN (SELECT hour_ms, local_date, harness FROM read_dirty_hours);
INSERT INTO read_hour_error_kinds
SELECT hour_ms, local_date, harness, project_key, model, route, error_kind, COUNT(*)
FROM routed_changed_events WHERE error_kind IS NOT NULL
GROUP BY hour_ms, local_date, harness, project_key, model, route, error_kind
ON CONFLICT DO UPDATE SET requests = requests + excluded.requests;

DELETE FROM read_dirty_days;
DELETE FROM read_dirty_hours;
DELETE FROM read_pending;
