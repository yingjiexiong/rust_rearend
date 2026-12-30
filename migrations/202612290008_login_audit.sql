-- 登录审计与限流共用记录；不保存密码、哈希或令牌。
CREATE TABLE login_attempts (
    id UUID PRIMARY KEY,
    source_ip INET NOT NULL,
    username VARCHAR(64),
    outcome VARCHAR(16) NOT NULL CHECK (outcome IN ('pending', 'success', 'failed', 'limited', 'error')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX login_attempts_ip_time_idx ON login_attempts (source_ip, created_at DESC);
CREATE INDEX login_attempts_ip_user_time_idx ON login_attempts (source_ip, username, created_at DESC);
CREATE INDEX login_attempts_created_idx ON login_attempts (created_at DESC, id DESC);
