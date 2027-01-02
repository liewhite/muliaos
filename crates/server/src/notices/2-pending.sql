-- 等用户处理的事（出卡、把 issue 交给他）不再记成通知：它们按现状列在待处理里，这里只推送。
-- 所以推送不再挂在通知上，要推的内容自己带着。还没送到的丢掉：重启前后这一下，推晚了也没用。

DROP TABLE push_delivery;

-- 还没送到的，每次推送、每台设备一行，送到或放弃了就删。notice：记下的那条通知，看过了就不推；只推不记的没有。
-- target：同 notice.target，打开了那个页面就不推。failures：失败过几次；next_at：在这之前不试；created_at：过太久就放弃。
CREATE TABLE push_delivery (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  device     TEXT NOT NULL REFERENCES push_device (endpoint) ON DELETE CASCADE,
  notice     INTEGER REFERENCES notice (id) ON DELETE CASCADE,
  title      TEXT NOT NULL,
  body       TEXT NOT NULL,
  target     TEXT NOT NULL,
  review     INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  failures   INTEGER NOT NULL,
  next_at    INTEGER NOT NULL
);
CREATE INDEX push_delivery_device ON push_delivery (device);
CREATE INDEX push_delivery_notice ON push_delivery (notice);
CREATE INDEX push_delivery_target ON push_delivery (target);

-- 以前出卡、交 issue 时记下的
DELETE FROM notice WHERE review OR title LIKE '% 在等你' OR title LIKE '等你处理 · %';
ALTER TABLE notice DROP COLUMN review;
