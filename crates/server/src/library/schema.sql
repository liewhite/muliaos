-- 记忆与 skill。owner：归哪个 agent，为空就是平台的。

-- 有名字的是平台的共享记忆（global 人人可读），没名字的是某个 agent 私有的。
CREATE TABLE memory (
  name    TEXT UNIQUE,
  owner   TEXT UNIQUE,
  content TEXT NOT NULL,
  CHECK ((name IS NULL) <> (owner IS NULL))
);
INSERT INTO memory (name, content) VALUES ('global', '');

CREATE TABLE skill (
  name  TEXT PRIMARY KEY,
  owner TEXT
);

-- 一个 skill 里的文件；每个 skill 都有 SKILL.md。
CREATE TABLE skill_file (
  skill   TEXT NOT NULL REFERENCES skill (name),
  path    TEXT NOT NULL,
  content BLOB NOT NULL,
  PRIMARY KEY (skill, path)
);
