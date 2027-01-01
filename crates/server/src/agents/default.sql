-- 新会话默认选哪个 agent，至多一行。
CREATE TABLE default_agent (
  only  INTEGER PRIMARY KEY CHECK (only = 1),
  agent TEXT NOT NULL REFERENCES agent (id) ON DELETE CASCADE
);
