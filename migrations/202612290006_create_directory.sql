-- 增加目录创建操作，不修改已有日志记录。
ALTER TABLE file_operation_logs DROP CONSTRAINT file_operation_logs_operation_check;
ALTER TABLE file_operation_logs ADD CONSTRAINT file_operation_logs_operation_check
    CHECK (operation IN ('upload', 'download', 'delete', 'move', 'create_dir'));
