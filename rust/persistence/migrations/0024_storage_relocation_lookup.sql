CREATE INDEX storage_changes_relocated_artifact ON storage_changes(artifact_id)
WHERE kind='source_paths_relocated';
