-- attempts fences stale lease holders, so it cannot reset on success.
ALTER TABLE coordinator_maintenance ADD COLUMN consecutive_retries BIGINT
    NOT NULL DEFAULT 0 CHECK (consecutive_retries BETWEEN 0 AND 6);

-- Only the most recent failure is known. Keep its absolute deadline, even
-- if an interrupted claim replaced the status without saving a new result.
UPDATE coordinator_maintenance SET consecutive_retries=1
WHERE last_status='retry' OR (last_status='running' AND last_error_code='job_failed');
