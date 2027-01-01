-- agent 与角色。时间是 Unix 毫秒。

-- key：名字的小写形式，不分大小写唯一。model 为空：用全局默认的。
-- roles、allow、deny：JSON 数组，角色名与规则原文。
CREATE TABLE agent (
  id          TEXT PRIMARY KEY,
  name        TEXT NOT NULL,
  key         TEXT NOT NULL UNIQUE,
  description TEXT NOT NULL,
  model       TEXT,
  team        TEXT,
  client_id   TEXT NOT NULL,
  path        TEXT NOT NULL,
  roles       TEXT NOT NULL,
  allow       TEXT NOT NULL,
  deny        TEXT NOT NULL,
  archived    INTEGER NOT NULL DEFAULT 0,
  created_at  INTEGER NOT NULL
);

-- 内置的 base、admin 有行时，是给它们加的规则。
CREATE TABLE role (
  name        TEXT PRIMARY KEY,
  description TEXT NOT NULL,
  allow       TEXT NOT NULL,
  deny        TEXT NOT NULL
);
