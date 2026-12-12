-- Private phase checkpoints belong to the durable scan job. Observations do
-- not become catalogue entries (or establish a backup floor) during discovery.
CREATE TABLE storage_scan_passes (
 job_id text PRIMARY KEY REFERENCES storage_jobs(job_id) ON DELETE CASCADE,
 sequence bigint NOT NULL, pass bigint NOT NULL
);
CREATE TABLE storage_scan_pages (
 job_id text NOT NULL REFERENCES storage_scan_passes(job_id) ON DELETE CASCADE,
 artifact_id text NOT NULL, pass bigint NOT NULL, record_json jsonb NOT NULL, captured_pass bigint NOT NULL,
 lineage text, created_at_ms bigint, root_key text, measurement text,
 PRIMARY KEY (job_id,artifact_id)
);
CREATE INDEX storage_scan_recovery_order ON storage_scan_pages
 (job_id,pass,lineage,created_at_ms DESC NULLS LAST,artifact_id);
CREATE INDEX storage_scan_saved_measurement ON storage_scan_pages(job_id,root_key,measurement)
 WHERE measurement IS NOT NULL;
CREATE TABLE storage_scan_roots (
 job_id text NOT NULL REFERENCES storage_scan_passes(job_id) ON DELETE CASCADE,
 root_key text NOT NULL, pass bigint NOT NULL, coverage jsonb NOT NULL, captured_at_ms bigint NOT NULL,
 PRIMARY KEY(job_id,root_key)
);
CREATE TABLE storage_scan_tracked (
 job_id text NOT NULL REFERENCES storage_scan_passes(job_id) ON DELETE CASCADE,
 path text NOT NULL, pass bigint NOT NULL,
 PRIMARY KEY(job_id,path)
);
CREATE INDEX storage_scan_pages_root ON storage_scan_pages(job_id,root_key,pass,artifact_id);
CREATE INDEX storage_artifacts_registered_group ON storage_artifacts
 ((record_json#>>'{artifact,group_id}'),artifact_id)
 WHERE removed_at_ms IS NULL AND (record_json#>>'{artifact,group_id}') IS NOT NULL;
UPDATE meta SET value='42' WHERE key='schema_version';
