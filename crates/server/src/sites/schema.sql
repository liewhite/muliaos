-- 给页面链接签名的密钥，只有一行，建库时就有。randomblob 由系统的随机数做种。
CREATE TABLE site_key (
  only  INTEGER PRIMARY KEY CHECK (only = 1),
  value BLOB NOT NULL
);
INSERT INTO site_key VALUES (1, randomblob(32));
