-- 看板领域。时间是 Unix 毫秒；agent、会话是编号。

-- assignee：agent 的编号、user，或为空（没指派）。owner 为空：那个 agent 已经删除。
CREATE TABLE issue (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  title       TEXT NOT NULL,
  description TEXT NOT NULL,
  status      TEXT NOT NULL,
  priority    TEXT NOT NULL,
  owner       TEXT,
  assignee    TEXT,
  created_at  INTEGER NOT NULL,
  updated_at  INTEGER NOT NULL
);

-- issue 要等 upstream 结束。
CREATE TABLE upstream (
  issue    INTEGER NOT NULL REFERENCES issue (id),
  upstream INTEGER NOT NULL REFERENCES issue (id),
  PRIMARY KEY (issue, upstream)
) WITHOUT ROWID;
CREATE INDEX upstream_downstream ON upstream (upstream);

-- 时间线，只增不改。actor、what 是 JSON，改这些类型时要加一步迁移。
CREATE TABLE activity (
  id    INTEGER PRIMARY KEY AUTOINCREMENT,
  issue INTEGER NOT NULL REFERENCES issue (id),
  actor TEXT NOT NULL,
  what  TEXT NOT NULL,
  at    INTEGER NOT NULL
);
CREATE INDEX activity_issue ON activity (issue, id);

-- 哪个会话处理哪个 issue。current：动态投给它；换下的不再投。nudged：停滞时已经催过，投了新动态就清掉。
CREATE TABLE worker (
  session TEXT PRIMARY KEY,
  issue   INTEGER NOT NULL REFERENCES issue (id),
  agent   TEXT NOT NULL,
  current INTEGER NOT NULL,
  nudged  INTEGER NOT NULL
);
CREATE UNIQUE INDEX worker_current ON worker (issue, agent) WHERE current;
