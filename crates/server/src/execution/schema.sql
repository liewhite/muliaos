-- 执行领域。时间是 Unix 毫秒。

-- 服务端的任期，只有一行。
CREATE TABLE epoch (
  only  INTEGER PRIMARY KEY CHECK (only = 1),
  value INTEGER NOT NULL
);

-- 客户端。token_hash 为空：已移除，再也连不上。machine：最近一次连上时报的（JSON）。seq：派发用到的最大序号。
CREATE TABLE client (
  id         TEXT PRIMARY KEY,
  name       TEXT NOT NULL,
  token_hash TEXT UNIQUE,
  machine    TEXT,
  seq        INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX client_name ON client (name) WHERE token_hash IS NOT NULL;

-- 一次执行。编号由提交的一方定；它存好结局后释放，这一行就删掉。
-- journal、seq：最近一次派发给了哪份执行记录、用的序号；空表示从没派发过。在发 Start 之前写。
-- canceled：要求取消了。settled：结局（JSON），空表示还没有；写上就不再变。
-- secrets：环境变量名 → vault 签发的引用（JSON），值不进库。
-- wanted_by：谁还要它的结局。owner 提交的一方，存好后释放；process 只有当时那个进程，重启就没人要了；
--   nobody 没人要了，已要求取消，一有结局就删。
-- kind：operation 是哪种（JSON），结局要对得上；单独存，读不懂 operation 时也能核对。
-- operation、settled 存的是 JSON；改这些类型时要加一步迁移，把旧行转成新写法。
CREATE TABLE execution (
  id         TEXT PRIMARY KEY,
  client_id  TEXT NOT NULL REFERENCES client (id),
  cwd        TEXT NOT NULL,
  secrets    TEXT NOT NULL,
  kind       TEXT NOT NULL,
  operation  TEXT NOT NULL,
  journal    TEXT,
  seq        INTEGER,
  canceled   INTEGER NOT NULL DEFAULT 0,
  wanted_by  TEXT NOT NULL CHECK (wanted_by IN ('owner', 'process', 'nobody')),
  settled    TEXT,
  created_at INTEGER NOT NULL,
  settled_at INTEGER,
  CHECK ((journal IS NULL) = (seq IS NULL)),
  CHECK (wanted_by <> 'nobody' OR (canceled AND settled IS NULL))
);
CREATE INDEX execution_open ON execution (client_id, created_at) WHERE settled IS NULL;
