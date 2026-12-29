-- 目录授权使用规范化的对象前缀：根目录为空字符串，其他前缀以 / 结尾。
-- 无授权默认拒绝；管理员角色拥有整个 bucket 的读写权限。
CREATE TABLE file_permissions (
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    prefix TEXT NOT NULL CHECK (prefix = '' OR right(prefix, 1) = '/'),
    can_read BOOLEAN NOT NULL DEFAULT FALSE,
    can_write BOOLEAN NOT NULL DEFAULT FALSE,
    PRIMARY KEY (user_id, prefix),
    CHECK (can_read OR can_write)
);

-- 真实 MinIO 对象可能并没有 files 元数据，因此日志需单独保存对象 key。
ALTER TABLE file_operation_logs ADD COLUMN object_key TEXT;
