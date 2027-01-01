-- 它挡着路又半天没动静，已经为哪个会话告诉过用户：一个会话只说一次。
ALTER TABLE trigger_def ADD COLUMN warned TEXT;
