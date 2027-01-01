-- 工作历史领域。agent 是编号，时间是 Unix 毫秒。

-- agent 记下的做过的事，只增不改，agent 删掉后也留着。day：那天的日期，YYYY-MM-DD。refs：JSON 数组。
-- importance：1 日常，2 值得注意，3 重大。session：在哪个会话里记的。
CREATE TABLE history (
  id         INTEGER PRIMARY KEY,
  agent      TEXT NOT NULL,
  day        TEXT NOT NULL,
  title      TEXT NOT NULL,
  summary    TEXT NOT NULL,
  refs       TEXT NOT NULL,
  importance INTEGER NOT NULL CHECK (importance BETWEEN 1 AND 3),
  session    TEXT,
  created_at INTEGER NOT NULL
);
CREATE INDEX history_day ON history (day);
CREATE INDEX history_agent ON history (agent, day);

CREATE TRIGGER history_no_update BEFORE UPDATE ON history BEGIN SELECT RAISE(ABORT, 'history is append-only'); END;
CREATE TRIGGER history_no_delete BEFORE DELETE ON history BEGIN SELECT RAISE(ABORT, 'history is append-only'); END;

-- rowid 是 history 的编号。只存索引不存原文，写法见 search.rs。
CREATE VIRTUAL TABLE history_text USING fts5(title, summary, refs, content='');

-- 失败的运行。会话里只有还停在失败上的看得出来，重试过就没了。
CREATE TABLE failure (
  id      INTEGER PRIMARY KEY,
  agent   TEXT NOT NULL,
  session TEXT NOT NULL,
  error   TEXT NOT NULL,
  at      INTEGER NOT NULL
);
CREATE INDEX failure_at ON failure (at);
