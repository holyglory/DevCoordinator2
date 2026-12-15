-- Unrelated artifact writes must not prevent a full discovery pass from
-- publishing its health. Order full passes independently of those writes.
ALTER TABLE storage_scan_state ADD COLUMN last_global_sequence BIGINT NOT NULL DEFAULT 0;
CREATE INDEX storage_live_cargo ON storage_artifacts(updated_at_ms,artifact_id)
    WHERE removed_at_ms IS NULL AND kind='build_output' AND record_json ? 'cargo_build';
