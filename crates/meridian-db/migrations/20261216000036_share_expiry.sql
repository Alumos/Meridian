-- How long a share stays open, learned whenever the share is checked: `long_term` for shares
-- without an end date, `expires_at` for the others. Both empty while 115 has not said.
ALTER TABLE share_links
    ADD COLUMN long_term  BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN expires_at TIMESTAMPTZ;
