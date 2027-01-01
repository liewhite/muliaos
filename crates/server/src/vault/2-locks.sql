-- 三种存法（lock）决定 sealed 里是什么：server 用主密钥加密（Fernet）；passkey 用用户的 passkey 加密，服务端解不开（JSON）；
-- plain 是明文。algorithm、address：是密钥对时，从私钥算出的公开身份。usage 多一种 sign：只能签名，私钥谁也拿不到。
ALTER TABLE secret RENAME TO old_secret;
CREATE TABLE secret (
  name        TEXT PRIMARY KEY,
  owner       TEXT,
  description TEXT NOT NULL,
  usage       TEXT NOT NULL CHECK (usage IN ('shell', 'scripts', 'sign')),
  lock        TEXT NOT NULL CHECK (lock IN ('server', 'passkey', 'plain')),
  sealed      TEXT NOT NULL,
  algorithm   TEXT,
  address     TEXT,
  CHECK ((algorithm IS NULL) = (address IS NULL)),
  CHECK (algorithm IS NULL OR lock <> 'plain'),
  CHECK (usage <> 'sign' OR algorithm IS NOT NULL)
);
INSERT INTO secret (name, owner, description, usage, lock, sealed)
  SELECT name, owner, description, usage, 'server', sealed FROM old_secret;
DROP TABLE old_secret;
