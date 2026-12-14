CREATE TABLE session (id TEXT PRIMARY KEY, title TEXT, directory TEXT, time_created INTEGER, time_updated INTEGER, task_type TEXT, parent_id TEXT);
CREATE TABLE model_usage (id TEXT PRIMARY KEY, provider_id TEXT, model_id TEXT, input_tokens INTEGER, output_tokens INTEGER, reasoning_tokens INTEGER, cache_read_input_tokens INTEGER, cache_creation_input_tokens INTEGER, duration_ms INTEGER, time_to_first_token_ms INTEGER, status TEXT, started_at INTEGER, session_id TEXT);
INSERT INTO session VALUES
 ('s1','Repair the build','C:\work\demo\',1700000000000,1700000002600,'interactive',NULL),
 ('s2','Worker',NULL,1700000000000,1700000002600,'subagent','s1'),
 ('s3','Fork','/work/demo',1700000000000,1700000002600,'fork','s1');
INSERT INTO model_usage VALUES
 ('running','p','GLM-5.3',1000,100,30,200,100,1500,400,'running',1700000000000,'s1'),
 ('pending','p','GLM-5.3',100,10,0,0,0,NULL,NULL,'running',1700000000000,'s1'),
 ('complete','p','GLM-5.3',1000,100,30,200,100,1500,400,'completed',1700000000000,'s1'),
 ('error','p','GLM-5.3',0,0,0,0,0,NULL,NULL,'error',1700000000000,'s2'),
 ('empty','p','GLM-5.3',0,0,0,0,0,NULL,NULL,'completed',1700000000000,'s2'),
 ('cancel','p','GLM-5.3',0,0,0,0,0,NULL,NULL,'cancelled',1700000000000,'s3'),
 ('nil',NULL,NULL,-10,1,0,-3,0,NULL,NULL,NULL,1700000001000,NULL);
