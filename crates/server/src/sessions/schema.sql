-- 会话领域。时间是 Unix 毫秒。

-- agent：编号。model 为空：用 agent 的。system：最近一次运行的固定说明，开始时定下，中途改了记忆也不变；没运行过为空。
-- error：最近一次运行为什么失败，只有失败时有。
CREATE TABLE session (
  id         TEXT PRIMARY KEY,
  agent      TEXT NOT NULL,
  model      TEXT,
  system     TEXT,
  state      TEXT NOT NULL CHECK (state IN ('idle', 'running', 'failed')),
  error      TEXT,
  created_at INTEGER NOT NULL,
  CHECK ((state = 'failed') = (error IS NOT NULL))
);
CREATE INDEX session_agent ON session (agent);

-- 收到、还没交给模型的消息。
CREATE TABLE mail (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  session_id TEXT NOT NULL REFERENCES session (id),
  mail       TEXT NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE INDEX mail_session ON mail (session_id, id);

-- 时间线，只在末尾加，从不改。body 是 JSON；summary：是不是压缩点，之前的不再交给模型。
CREATE TABLE entry (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  session_id TEXT NOT NULL REFERENCES session (id),
  body       TEXT NOT NULL,
  summary    INTEGER NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE INDEX entry_session ON entry (session_id, id);
CREATE INDEX entry_summary ON entry (session_id, id) WHERE summary;

-- 一条回复里的工具调用各到哪一步（JSON）。position：回复里的第几个调用。
CREATE TABLE tool_call (
  entry_id INTEGER NOT NULL REFERENCES entry (id),
  position INTEGER NOT NULL,
  progress TEXT NOT NULL,
  open     INTEGER NOT NULL,
  PRIMARY KEY (entry_id, position)
) WITHOUT ROWID;
CREATE INDEX tool_call_open ON tool_call (entry_id) WHERE open;

-- mail、body、progress 存的是 JSON；改这些类型时要加一步迁移，把旧行转成新写法。
