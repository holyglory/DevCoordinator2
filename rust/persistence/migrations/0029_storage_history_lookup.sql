-- Use the receipt pair for an exact artifact lookup. A job can have several
-- steps for one artifact. The global history page has its own stable order.
CREATE INDEX storage_receipts_by_artifact ON storage_item_receipts(artifact_id,job_id);
CREATE INDEX storage_jobs_history ON storage_jobs(created_at_ms DESC,job_id DESC);
