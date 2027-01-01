-- 最近一次运行给模型的 MCP 工具（JSON），和 system 一样开始时定下，中途不变。
ALTER TABLE session ADD COLUMN mcp_tools TEXT NOT NULL DEFAULT '[]';
