-- secret。owner：归哪个 agent，为空就是平台的。sealed：用主密钥加密的值（Fernet）。
-- usage：shell 任意命令都能注入；scripts 只给 skill 脚本。
CREATE TABLE secret (
  name        TEXT PRIMARY KEY,
  owner       TEXT,
  description TEXT NOT NULL,
  usage       TEXT NOT NULL CHECK (usage IN ('shell', 'scripts')),
  sealed      TEXT NOT NULL
);
