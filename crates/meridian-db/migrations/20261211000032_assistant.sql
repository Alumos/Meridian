-- Conversations of the web assistant. Each SuperAdmin has their own sessions; the server
-- keeps nothing of them in memory, and a periodic cleanup bounds how much they take up.
CREATE TABLE IF NOT EXISTS assistant_sessions (
    id         UUID PRIMARY KEY DEFAULT uuidv7(),
    user_id    UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    title      TEXT NOT NULL DEFAULT '',
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_assistant_sessions_user
    ON assistant_sessions (user_id, updated_at DESC);

-- `buttons` holds rows of {label, action}; the action is handed back to the server when the
-- button is pressed. `consumed` marks a message whose one-shot buttons (saving a share) were
-- used, so a second window cannot run them again.
CREATE TABLE IF NOT EXISTS assistant_messages (
    id         UUID PRIMARY KEY DEFAULT uuidv7(),
    session_id UUID NOT NULL REFERENCES assistant_sessions(id) ON DELETE CASCADE,
    role       TEXT NOT NULL CHECK (role IN ('user', 'assistant')),
    format     TEXT NOT NULL CHECK (format IN ('plain', 'html', 'markdown')),
    content    TEXT NOT NULL DEFAULT '',
    card       JSONB,
    buttons    JSONB,
    meta       JSONB,
    status     TEXT NOT NULL DEFAULT 'done' CHECK (status IN ('done', 'streaming', 'error')),
    consumed   BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_assistant_messages_session
    ON assistant_messages (session_id, created_at, id);
