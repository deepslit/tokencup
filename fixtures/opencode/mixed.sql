CREATE TABLE session (id TEXT PRIMARY KEY, title TEXT, directory TEXT, time_created INTEGER, time_updated INTEGER, parent_id TEXT);
CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
CREATE TABLE part (id TEXT PRIMARY KEY, session_id TEXT, message_id TEXT, time_updated INTEGER, data TEXT);
CREATE TABLE session_v2 (id TEXT PRIMARY KEY, title TEXT, directory TEXT, time_created INTEGER, time_updated INTEGER);
CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
CREATE TABLE session_part (message_id TEXT, session_id TEXT, ordinal INTEGER, type TEXT, time_updated INTEGER, data TEXT);
INSERT INTO session VALUES ('mixed','Fix the build','C:\work\demo-app\',1000,1100,NULL),('child','Child',NULL,1300,2000,'mixed');
INSERT INTO session_v2 VALUES ('mixed','Repair build','C:\work\demo-app\',1000,1400);
INSERT INTO message VALUES
 ('same','mixed',1100,1300,'{"role":"assistant","modelID":"old-copy","tokens":{"input":10},"time":{"created":1100,"completed":1300}}'),
 ('stale','mixed',1200,1200,'{"role":"assistant","modelID":"old-copy","tokens":{"input":30},"time":{"created":1200,"completed":1400}}'),
 ('v1','mixed',1300,1600,'{"role":"assistant","modelID":"deepseek-v4-pro","cost":0.0023113,"tokens":{"input":3272,"output":383,"reasoning":419,"cache":{"read":52480,"write":8}},"time":{"created":1300,"streamed":1200,"completed":1600}}'),
 ('child-msg','child',1400,2000,'{"role":"assistant","tokens":{"input":1,"output":1},"time":{"completed":1500}}'),
 ('invalid','mixed',1300,1400,'broken JSON');
INSERT INTO session_message VALUES
 ('same','mixed','assistant',1100,1300,'{"model":{"id":"new-copy"},"tokens":{"input":20,"cache":{"read":30}},"time":{"created":1100,"streamed":1250,"completed":1300}}'),
 ('stale','mixed','assistant',1200,1500,'{"model":{"id":"latest"},"tokens":{"input":40},"time":{"created":1200}}'),
 ('compact','mixed','compaction',1400,1500,'{"model":"test-compaction","tokens":{"input":300},"status":"failed","time":{"created":1400}}'),
 ('user','mixed','user',1400,1500,'{"tokens":{"input":100},"time":{"created":1400,"completed":1500}}'),
 ('zero','mixed','assistant',1400,1500,'{"tokens":{"input":0},"time":{"created":1400,"completed":1500}}');
INSERT INTO part VALUES ('one','mixed','v1',1600,'{"type":"tool","tool":"read"}');
INSERT INTO session_part VALUES ('same','mixed',1,'tool',1250,'{"tool":"edit"}'),('same','mixed',2,'tool',1260,'{"tool":"edit"}');
