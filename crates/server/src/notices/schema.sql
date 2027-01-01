-- 通知领域。时间是 Unix 毫秒。

-- target：点开去哪，JSON；同一个目标写法总是相同，按它查。review：是不是请用户审核，横幅上带「通过」「打回」。
-- 会话、issue 的未读不另存：有指向它的未读通知就是未读。
CREATE TABLE notice (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  title      TEXT NOT NULL,
  body       TEXT NOT NULL,
  target     TEXT NOT NULL,
  review     INTEGER NOT NULL,
  unread     INTEGER NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE INDEX notice_target ON notice (target);
CREATE INDEX notice_unread ON notice (target) WHERE unread;

-- 平台推送用的私钥（VAPID），只有一行。换了它，全部设备都要重新订阅。
CREATE TABLE push_key (
  only_one INTEGER PRIMARY KEY CHECK (only_one = 1),
  secret   BLOB NOT NULL
);

-- 要推送的设备，即浏览器的订阅。endpoint 谁拿到都能往这台设备推，不进日志。login：它用哪次登录，退出时一起删。
CREATE TABLE push_device (
  endpoint TEXT PRIMARY KEY,
  p256dh   TEXT NOT NULL,
  auth     TEXT NOT NULL,
  login    TEXT NOT NULL
);

-- 还没送到的，每条通知、每台设备一行，送到或放弃了就删。failures：失败过几次；next_at：在这之前不试。
CREATE TABLE push_delivery (
  notice   INTEGER NOT NULL REFERENCES notice (id) ON DELETE CASCADE,
  device   TEXT NOT NULL REFERENCES push_device (endpoint) ON DELETE CASCADE,
  failures INTEGER NOT NULL,
  next_at  INTEGER NOT NULL,
  PRIMARY KEY (notice, device)
) WITHOUT ROWID;
CREATE INDEX push_delivery_device ON push_delivery (device);
