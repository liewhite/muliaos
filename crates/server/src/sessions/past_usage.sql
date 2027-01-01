-- 用量以前只在条目里，补记到 usage 领域的表里。之后由 store::append 记。
INSERT INTO usage (agent, session, model, input, output, cache_read, cache_write, at)
SELECT agent, session_id, model, used ->> '$.input', used ->> '$.output', used ->> '$.cache_read', used ->> '$.cache_write', at
FROM (
  SELECT session.agent, session_id, body ->> '$.model' AS model, entry.created_at AS at, entry.id,
         coalesce(body -> '$.end.usage', body -> '$.usage') AS used
  FROM entry JOIN session ON session.id = session_id
  WHERE body ->> '$.kind' IN ('reply', 'summary')
)
WHERE used IS NOT NULL ORDER BY id;
