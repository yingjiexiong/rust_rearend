-- 将已有未撤销 refresh token 的最长有效期收紧到创建后 8 小时。
UPDATE refresh_tokens
SET expires_at = LEAST(expires_at, created_at + interval '8 hours')
WHERE revoked_at IS NULL;
