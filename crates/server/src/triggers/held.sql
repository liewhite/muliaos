-- 被挡着没有，每次现问上一次开的会话，不再存跳过次数（#2200）。
ALTER TABLE trigger_def DROP COLUMN skipped;
