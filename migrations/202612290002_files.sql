-- 文件元数据与操作日志。MinIO 对象使用独立随机 key，不使用用户输入的路径。
CREATE TABLE files (
    id UUID PRIMARY KEY,
    owner_id UUID NOT NULL REFERENCES users(id),
    directory TEXT NOT NULL,
    filename TEXT NOT NULL,
    object_key TEXT NOT NULL UNIQUE,
    size_bytes BIGINT NOT NULL CHECK (size_bytes >= 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX files_owner_directory_idx ON files (owner_id, directory);

-- 文件不存在或上传失败时 file_id 可为空；日志不保存凭据或文件内容。
CREATE TABLE file_operation_logs (
    id UUID PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES users(id),
    file_id UUID,
    operation VARCHAR(16) NOT NULL CHECK (operation IN ('upload', 'download')),
    outcome VARCHAR(16) NOT NULL CHECK (outcome IN ('success', 'failed')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX file_operation_logs_user_created_idx ON file_operation_logs (user_id, created_at DESC);
