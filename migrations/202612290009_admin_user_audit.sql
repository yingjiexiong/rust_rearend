CREATE TABLE admin_user_operation_logs (
    id UUID PRIMARY KEY,
    operator_id UUID NOT NULL REFERENCES users(id),
    target_user_id UUID REFERENCES users(id),
    operation VARCHAR(32) NOT NULL CHECK (operation IN ('create_user', 'disable_user', 'enable_user', 'reset_password')),
    outcome VARCHAR(16) NOT NULL CHECK (outcome IN ('success', 'failed')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX admin_user_operation_logs_created_idx ON admin_user_operation_logs (created_at DESC, id DESC);
