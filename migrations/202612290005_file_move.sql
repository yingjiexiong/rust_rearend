-- 移动日志同时记录源路径和目标路径；不修改已有日志。
ALTER TABLE file_operation_logs ADD COLUMN destination_key TEXT;
ALTER TABLE file_operation_logs DROP CONSTRAINT file_operation_logs_operation_check;
ALTER TABLE file_operation_logs ADD CONSTRAINT file_operation_logs_operation_check CHECK (operation IN ('upload', 'download', 'delete', 'move'));
