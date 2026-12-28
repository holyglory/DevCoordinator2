-- A small current projection. Immutable review revisions retain every decision.
-- The protocol bounds writes. A report's category rows travel independently.
ALTER TABLE review_records DROP CONSTRAINT review_records_record_json_check;
CREATE TABLE review_workflows (
    repository_id TEXT NOT NULL REFERENCES repositories(repository_id),
    cause TEXT NOT NULL,
    reference TEXT NOT NULL REFERENCES review_records(revision_ref),
    stage TEXT NOT NULL CHECK(stage IN ('trial','instrument','applied','retained')),
    method TEXT NOT NULL,
    owner TEXT NOT NULL,
    next_measurement TEXT NOT NULL,
    deferred_windows BIGINT NOT NULL DEFAULT 0,
    reassessment TEXT,
    through_ms BIGINT NOT NULL,
    PRIMARY KEY (repository_id,cause)
);
CREATE INDEX review_workflows_reference ON review_workflows(reference);
CREATE TABLE review_uses (
    reference TEXT NOT NULL REFERENCES review_records(revision_ref),
    cause TEXT NOT NULL,
    outcome_id TEXT NOT NULL REFERENCES tasks(task_id),
    event_id BIGINT NOT NULL REFERENCES plan_events(event_id),
    use_json JSONB NOT NULL,
    recorded_at_ms BIGINT NOT NULL,
    PRIMARY KEY (event_id)
);
CREATE UNIQUE INDEX review_uses_once ON review_uses(reference,cause,outcome_id,(use_json ? 'skipped_reason'));
CREATE TRIGGER review_uses_no_update BEFORE UPDATE ON review_uses FOR EACH ROW EXECUTE FUNCTION dc2_reject_history_mutation();
CREATE TRIGGER review_uses_no_delete BEFORE DELETE ON review_uses FOR EACH ROW EXECUTE FUNCTION dc2_reject_history_mutation();
-- Never rewrite or silently conclude an outstanding pre-upgrade experiment.
CREATE FUNCTION dc2_import_review_workflows() RETURNS void LANGUAGE sql AS $$
INSERT INTO review_workflows(repository_id,cause,reference,stage,method,owner,next_measurement,through_ms)
SELECT repository_id,record_id,revision_ref,record_json#>>'{experiment,disposition}',
       record_json#>>'{efficiency,workflowChange}',record_json#>>'{efficiency,owner}',
       record_json#>>'{efficiency,nextMeasurement}',window_end_ms
FROM review_records r
WHERE record_json->>'version'='2' AND record_json#>>'{experiment,disposition}' IN ('applied','retained')
  AND NOT EXISTS (SELECT 1 FROM review_records n WHERE n.record_id=r.record_id AND n.revision>r.revision)
ON CONFLICT DO NOTHING;
$$;
SELECT dc2_import_review_workflows();
