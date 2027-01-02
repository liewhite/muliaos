-- MCP server 的 OAuth 登录凭据，每个 server 一份。sealed：rmcp 的 StoredCredentials（JSON），用主密钥加密（Fernet）。
CREATE TABLE mcp_login (
  server TEXT PRIMARY KEY,
  sealed TEXT NOT NULL
);
