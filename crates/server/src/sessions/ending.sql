-- 工具调用的结局从「是不是出错」改成四种：done、refused、interrupted、declined。
-- 旧行按平台自己写下的固定说法认出被打断和用户没同意的，其余出错的当 refused。
UPDATE tool_call SET progress = json_set(json_remove(progress, '$.output.is_error'), '$.output.ending', CASE
    WHEN progress ->> '$.output.text' LIKE 'killed: canceled%' THEN 'interrupted'
    WHEN NOT (progress ->> '$.output.is_error') THEN 'done'
    WHEN progress ->> '$.output.text' LIKE '[没有执行：这次运行被停止了。]%'
      OR progress ->> '$.output.text' LIKE '[没有等到答复：这次运行被停止了。]%'
      OR progress ->> '$.output.text' LIKE '[没有执行：开始之前就取消了。]%'
      OR progress ->> '$.output.text' LIKE '[没有执行：这条回复没有写完就断了%'
      OR progress ->> '$.output.text' LIKE '[不知道做成了没有：%'
      OR progress ->> '$.output.text' LIKE '[搬到新系统时这个调用还没做完%'
      OR progress ->> '$.output.text' = '它被停止了，没有做完。' THEN 'interrupted'
    WHEN progress ->> '$.output.text' LIKE '%用户没有同意，没有做%' THEN 'declined'
    ELSE 'refused'
  END)
WHERE progress ->> '$.kind' = 'done';

-- ask_agent 等到了、还没接着做的：thread 的结局只有做完、失败、被停止三种。
UPDATE tool_call SET progress = json_set(json_remove(progress, '$.answer.output.is_error'), '$.answer.output.ending', CASE
    WHEN progress ->> '$.answer.output.text' = '它被停止了，没有做完。' THEN 'interrupted'
    WHEN progress ->> '$.answer.output.is_error' THEN 'refused'
    ELSE 'done'
  END)
WHERE progress ->> '$.kind' = 'answered' AND progress ->> '$.answer.kind' = 'thread';
