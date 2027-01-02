-- 异地备份验证到哪了，只有一行；从没验证过就没有。时刻是 Unix 毫秒。
-- started：第一次验证是什么时候开始的。mark：最近一次开始时留下的记号，恢复出来的副本里要有它。
-- verified：最近一次验证成功。warned：上次告诉用户很久没成功。
CREATE TABLE backup (
  one      INTEGER PRIMARY KEY CHECK (one = 1),
  started  INTEGER NOT NULL,
  mark     INTEGER NOT NULL,
  verified INTEGER,
  warned   INTEGER
);
