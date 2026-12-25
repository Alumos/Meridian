-- Rotten Tomatoes critic scores fetched from MDBList. Its terms allow a local copy for at
-- most 7 days, so rows are deleted once they are older. A NULL score means "none known".
CREATE TABLE tomatoes_ratings (
    is_movie    BOOLEAN     NOT NULL,
    tmdb_id     BIGINT      NOT NULL,
    critics     SMALLINT    CHECK (critics BETWEEN 0 AND 100),
    fetched_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (is_movie, tmdb_id)
);
