-- MCP server 的配置。owner：归哪个 agent，为空就是平台的。transport：怎么连（JSON），引用 secret 时写的是名字。
CREATE TABLE mcp_server (
  name      TEXT PRIMARY KEY,
  owner     TEXT,
  enabled   INTEGER NOT NULL,
  transport TEXT NOT NULL
);
