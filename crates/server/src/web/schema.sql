-- 登录着的设备。token_hash：令牌的哈希，令牌只在浏览器里。
-- proof：令牌和登录时的密码合起来的哈希，密码改了就对不上。时间是 Unix 毫秒。
CREATE TABLE login (
  token_hash TEXT PRIMARY KEY,
  proof      TEXT NOT NULL,
  expires_at INTEGER NOT NULL
);
