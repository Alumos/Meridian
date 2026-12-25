-- Plugin market: repositories (GitHub) that list installable plugin packages,
-- and library covers that plugins such as 动态封面 can set.

-- Last fetched `index.json` of each repository, and why the last sync failed.
ALTER TABLE plugin_repositories
    ADD COLUMN index_json  JSONB,
    ADD COLUMN last_error  TEXT,
    ADD COLUMN created_at  TIMESTAMPTZ NOT NULL DEFAULT now();

-- Where a package installed from a repository came from (NULL for built-in plugins).
ALTER TABLE plugin_packages
    ADD COLUMN repository_id UUID REFERENCES plugin_repositories(id) ON DELETE SET NULL;

INSERT INTO plugin_repositories (name, index_url, is_official)
VALUES ('Meridian 官方插件',
        'https://raw.githubusercontent.com/Alumos/meridian-plugins/main/index.json',
        TRUE)
ON CONFLICT (index_url) DO NOTHING;

-- Cover image of a library, stored in the image cache like posters.
ALTER TABLE libraries
    ADD COLUMN cover_sha256     CHAR(64),
    ADD COLUMN cover_mime       TEXT,
    ADD COLUMN cover_updated_at TIMESTAMPTZ;
