-- model：建会话时指定的模型 `<服务商>:<模型名>`，建好后不变（#2031）；空＝每次运行跟 agent 配置走。
ALTER TABLE session ADD COLUMN model TEXT;
