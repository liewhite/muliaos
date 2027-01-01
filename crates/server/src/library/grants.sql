-- 用户说过「以后一样的都同意」的脚本：脚本、参数、secret、skill 的内容都一样才算一样。args、secrets 是 JSON 数组。
CREATE TABLE script_grant (
  id         INTEGER PRIMARY KEY,
  agent      TEXT NOT NULL,
  skill      TEXT NOT NULL,
  script     TEXT NOT NULL,
  args       TEXT NOT NULL,
  secrets    TEXT NOT NULL,
  files_hash TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  UNIQUE (agent, skill, script, args, secrets, files_hash)
);
