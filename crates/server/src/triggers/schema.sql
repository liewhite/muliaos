-- 触发器领域。时间是 Unix 毫秒；agent、会话是编号。

-- key：名字的小写形式。how（怎么触发）、phase（开关和下次到期）、fault、stream（常驻命令做到哪里）是 JSON，改这些类型时要加一步迁移。
-- revision：每次有人改就加一，按旧配置做到一半的就此作废。skipped：上一次还没做完而连续跳过几次。
-- baseline：前置检查上一次的输出，只有「变了才触发」的有。
CREATE TABLE trigger_def (
  id           TEXT PRIMARY KEY,
  name         TEXT NOT NULL,
  key          TEXT NOT NULL UNIQUE,
  agent        TEXT NOT NULL,
  prompt       TEXT NOT NULL,
  how          TEXT NOT NULL,
  phase        TEXT NOT NULL,
  revision     INTEGER NOT NULL,
  skipped      INTEGER NOT NULL,
  last_session TEXT,
  last_fired   INTEGER,
  baseline     TEXT,
  fault        TEXT,
  stream       TEXT NOT NULL
);
