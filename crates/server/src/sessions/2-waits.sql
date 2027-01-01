-- parent、thread：委派开出的会话，是谁开的、叫什么；同一个会话给同一个 agent 的同名 thread 只有一个。
-- awaited：有用户在等它做完。compact：用户要求压缩，还没做。
ALTER TABLE session ADD COLUMN parent TEXT REFERENCES session (id);
ALTER TABLE session ADD COLUMN thread TEXT;
ALTER TABLE session ADD COLUMN awaited INTEGER NOT NULL DEFAULT 0;
ALTER TABLE session ADD COLUMN compact INTEGER NOT NULL DEFAULT 0;
-- stopping：上级停了，它也要停，还没停好。
ALTER TABLE session ADD COLUMN stopping INTEGER NOT NULL DEFAULT 0;
-- active_at：最近一次有动静。
ALTER TABLE session ADD COLUMN active_at INTEGER NOT NULL DEFAULT 0;
UPDATE session SET active_at = max(created_at, coalesce((SELECT max(created_at) FROM entry WHERE session_id = session.id), 0));
CREATE INDEX session_active ON session (active_at) WHERE parent IS NULL;
CREATE UNIQUE INDEX session_thread ON session (parent, agent, thread) WHERE parent IS NOT NULL;

-- 会话在等的事，等到了就删掉、把结果作为消息投给它。what 是 JSON；on_session：等的是哪个会话做完。
-- due：到这时唤醒它，或投一次检查，之后每隔 every 毫秒再投。
CREATE TABLE wait (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  session_id TEXT NOT NULL REFERENCES session (id),
  what       TEXT NOT NULL,
  on_session TEXT REFERENCES session (id),
  every      INTEGER,
  due        INTEGER,
  created_at INTEGER NOT NULL
);
CREATE INDEX wait_session ON wait (session_id);
CREATE INDEX wait_on ON wait (on_session) WHERE on_session IS NOT NULL;
CREATE INDEX wait_due ON wait (due) WHERE due IS NOT NULL;

-- tool_call.open 从此有三种：0 做完了，1 轮到平台做，2 在等别人答复。
CREATE INDEX tool_call_asking ON tool_call (entry_id) WHERE open = 2;
