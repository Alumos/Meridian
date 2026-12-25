-- Film series ("合集"): `metadata_json.collection` holds the TMDb collection of a movie.
CREATE INDEX idx_media_items_collection
    ON media_items (((metadata_json->'collection'->>'id')::bigint))
    WHERE metadata_json->'collection'->>'id' IS NOT NULL;
