-- 为目录删除增加独立日志类型，保留已有日志数据。
ALTER TABLE file_operation_logs DROP CONSTRAINT file_operation_logs_operation_check;
ALTER TABLE file_operation_logs ADD CONSTRAINT file_operation_logs_operation_check
    CHECK (operation IN ('upload', 'download', 'delete', 'move', 'create_dir', 'delete_dir'));
