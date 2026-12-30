-- 删除权限单独授权，已有用户默认不获得删除权限。
ALTER TABLE file_permissions ADD COLUMN can_delete BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE file_permissions DROP CONSTRAINT file_permissions_check;
ALTER TABLE file_permissions ADD CONSTRAINT file_permissions_any_permission_check CHECK (can_read OR can_write OR can_delete);
ALTER TABLE file_operation_logs DROP CONSTRAINT file_operation_logs_operation_check;
ALTER TABLE file_operation_logs ADD CONSTRAINT file_operation_logs_operation_check CHECK (operation IN ('upload', 'download', 'delete'));
ALTER TABLE file_operation_logs DROP CONSTRAINT file_operation_logs_outcome_check;
ALTER TABLE file_operation_logs ADD CONSTRAINT file_operation_logs_outcome_check CHECK (outcome IN ('pending', 'success', 'failed'));
