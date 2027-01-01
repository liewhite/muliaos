-- 每次模型请求用了多少 token，只增不改，agent、会话删掉后也留着。model：`<服务商>:<模型>`。
-- input 含缓存读写的部分。at 是 Unix 毫秒。
CREATE TABLE usage (
  id          INTEGER PRIMARY KEY,
  agent       TEXT NOT NULL,
  session     TEXT NOT NULL,
  model       TEXT NOT NULL,
  input       INTEGER NOT NULL,
  output      INTEGER NOT NULL,
  cache_read  INTEGER NOT NULL,
  cache_write INTEGER NOT NULL,
  at          INTEGER NOT NULL
);
CREATE INDEX usage_at ON usage (at);

CREATE TRIGGER usage_no_update BEFORE UPDATE ON usage BEGIN SELECT RAISE(ABORT, 'usage is append-only'); END;
CREATE TRIGGER usage_no_delete BEFORE DELETE ON usage BEGIN SELECT RAISE(ABORT, 'usage is append-only'); END;
