-- Times are milliseconds since 1970 (UTC).
CREATE TABLE batches (
    id              TEXT PRIMARY KEY,
    api_key_name    TEXT NOT NULL,
    profile         TEXT NOT NULL,
    template        TEXT NOT NULL,
    reply_to        TEXT,
    idempotency_key TEXT,
    request_hash    TEXT NOT NULL,
    send_at         INTEGER NOT NULL,
    created_at      INTEGER NOT NULL
);

CREATE UNIQUE INDEX batches_idempotency
    ON batches (api_key_name, idempotency_key)
    WHERE idempotency_key IS NOT NULL;

CREATE TABLE emails (
    id              TEXT PRIMARY KEY,
    batch_id        TEXT NOT NULL REFERENCES batches (id) ON DELETE CASCADE,
    profile         TEXT NOT NULL,
    position        INTEGER NOT NULL,
    recipient       TEXT NOT NULL,
    cc              TEXT NOT NULL,           -- JSON list
    bcc             TEXT NOT NULL,           -- JSON list
    recipient_count INTEGER NOT NULL,        -- to + cc + bcc
    subject         TEXT NOT NULL,
    html            TEXT NOT NULL,
    text            TEXT,
    status          TEXT NOT NULL CHECK (status IN
                    ('queued', 'sending', 'sent', 'failed', 'cancelled', 'interrupted')),
    attempts        INTEGER NOT NULL DEFAULT 0,
    next_attempt_at INTEGER NOT NULL,
    attempted_at    INTEGER,
    sent_at         INTEGER,
    last_error      TEXT
);

CREATE INDEX emails_queue ON emails (profile, status, next_attempt_at);
CREATE INDEX emails_usage ON emails (profile, attempted_at);
CREATE INDEX emails_batch ON emails (batch_id, position);

CREATE TABLE attachments (
    id           INTEGER PRIMARY KEY,
    batch_id     TEXT NOT NULL REFERENCES batches (id) ON DELETE CASCADE,
    file_name    TEXT NOT NULL,
    content_type TEXT NOT NULL,
    content      BLOB NOT NULL
);

CREATE INDEX attachments_batch ON attachments (batch_id);
