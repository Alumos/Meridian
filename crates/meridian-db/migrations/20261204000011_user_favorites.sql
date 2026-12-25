-- FR-05 per-user favorites shared by the Web Cinema and Emby-protocol clients.
CREATE TABLE IF NOT EXISTS user_favorites (
    user_id        UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    media_item_id  UUID NOT NULL REFERENCES media_items(id) ON DELETE CASCADE,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, media_item_id)
);
