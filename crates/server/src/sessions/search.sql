-- 会话搜索的全文索引：rowid 是条目编号，每个条目都有一行（没有可搜的就是空的），所以看最大的编号就知道补到了哪里。
-- 只存索引不存原文。写法见 search.rs。
CREATE VIRTUAL TABLE entry_text USING fts5(text, content='', contentless_delete=1);

-- 按天回顾时用。
CREATE INDEX entry_time ON entry (created_at);
