-- A stopped metadata recovery does not have a usable running generation.
-- Keep the original generation identities and recovery evidence separately.
CREATE TABLE deployment_record_recoveries (
  deployment_id TEXT PRIMARY KEY,
  repository_id TEXT NOT NULL,
  worktree_id TEXT NOT NULL,
  archive_sha256 TEXT NOT NULL,
  plan_sha256 TEXT NOT NULL,
  generation_floor BIGINT NOT NULL CHECK (generation_floor BETWEEN 0 AND 4294967295),
  recovered_at TEXT NOT NULL,
  receipt_json JSONB NOT NULL
);

CREATE TRIGGER deployment_record_recoveries_immutable
BEFORE UPDATE OR DELETE ON deployment_record_recoveries
FOR EACH ROW EXECUTE FUNCTION dc2_reject_history_mutation();

UPDATE meta SET value='41' WHERE key='schema_version';
