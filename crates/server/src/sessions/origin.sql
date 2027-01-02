-- 别的来源的消息记下是哪一类（Source::Other 的 origin）。以前只有给模型看的名字，按各处起名的写法认出来。
UPDATE entry SET body = json_set(body, '$.source.origin', CASE
    WHEN body ->> '$.source.label' LIKE '定时检查%' THEN 'check'
    WHEN body ->> '$.source.label' LIKE '触发器 %' THEN 'trigger'
    WHEN body ->> '$.source.label' LIKE 'issue %' THEN 'issue'
    WHEN body ->> '$.source.label' LIKE 'agent %' THEN 'agent'
    WHEN body ->> '$.source.label' LIKE '后台任务%' THEN 'job'
    WHEN body ->> '$.source.label' LIKE '委派给 %' OR body ->> '$.source.label' = '你委派的 thread' THEN 'thread'
    WHEN body ->> '$.source.label' = '你约的唤醒' THEN 'wake'
    WHEN body ->> '$.source.label' = '命令行' THEN 'cli'
  END)
WHERE body ->> '$.kind' = 'mail' AND body ->> '$.source.kind' = 'other';

UPDATE mail SET mail = json_set(mail, '$.source.origin', CASE
    WHEN mail ->> '$.source.label' LIKE '定时检查%' THEN 'check'
    WHEN mail ->> '$.source.label' LIKE '触发器 %' THEN 'trigger'
    WHEN mail ->> '$.source.label' LIKE 'issue %' THEN 'issue'
    WHEN mail ->> '$.source.label' LIKE 'agent %' THEN 'agent'
    WHEN mail ->> '$.source.label' LIKE '后台任务%' THEN 'job'
    WHEN mail ->> '$.source.label' LIKE '委派给 %' OR mail ->> '$.source.label' = '你委派的 thread' THEN 'thread'
    WHEN mail ->> '$.source.label' = '你约的唤醒' THEN 'wake'
    WHEN mail ->> '$.source.label' = '命令行' THEN 'cli'
  END)
WHERE mail ->> '$.source.kind' = 'other';

-- 有没认出的就让迁移失败（整体退回），不留下读不出来的行。
CREATE TEMP TABLE origin_check (origin TEXT NOT NULL);
INSERT INTO origin_check SELECT body ->> '$.source.origin' FROM entry
  WHERE body ->> '$.kind' = 'mail' AND body ->> '$.source.kind' = 'other';
INSERT INTO origin_check SELECT mail ->> '$.source.origin' FROM mail WHERE mail ->> '$.source.kind' = 'other';
DROP TABLE origin_check;
