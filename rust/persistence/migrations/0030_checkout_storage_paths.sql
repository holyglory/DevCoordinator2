-- Use bounded UTF-8 prefixes even for deep paths and historical owner IDs.
-- Candidates are checked against the full owner and path by project refresh.
CREATE INDEX storage_checkout_path_live ON storage_artifacts (
    (left(projection_repository_id,128) COLLATE "C"),
    (left(COALESCE(record_json#>>'{locator,path}',record_json#>>'{locator,target}'),256) COLLATE "C")
) WHERE removed_at_ms IS NULL AND kind IN ('worktree','build_output','dependency_cache');
