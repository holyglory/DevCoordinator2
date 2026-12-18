-- Each registration names one explicit SSH destination, never a peer directory.
CREATE TABLE execution_hosts (
    name TEXT PRIMARY KEY,
    target TEXT NOT NULL UNIQUE,
    owner_uid BIGINT NOT NULL CHECK (owner_uid > 0),
    worker_id TEXT UNIQUE,
    windows BOOLEAN NOT NULL DEFAULT false,
    health JSONB,
    sampled_at BIGINT,
    problem TEXT,
    pending_pause BOOLEAN
);

-- Keep result material private on disk. A successful transfer and a successful
-- acknowledgement are separate transitions across the SSH boundary.
CREATE TABLE execution_jobs (
    id TEXT PRIMARY KEY,
    request_key TEXT NOT NULL UNIQUE,
    request_sha TEXT NOT NULL,
    owner_uid BIGINT NOT NULL,
    host TEXT NOT NULL,
    job JSONB NOT NULL,
    phase TEXT NOT NULL,
    created_at BIGINT NOT NULL,
    retry_at BIGINT NOT NULL DEFAULT 0,
    attempts BIGINT NOT NULL DEFAULT 0,
    commit_requested BOOLEAN NOT NULL DEFAULT false,
    problem TEXT,
    exit_code INTEGER,
    result_sha256 TEXT
);
CREATE INDEX execution_jobs_pending ON execution_jobs(host, retry_at,created_at)
    WHERE phase NOT IN ('released','rejected');

-- Rehydrate destination holds before opening capacity after daemon recovery.
CREATE TABLE execution_admissions (
    id TEXT PRIMARY KEY,
    item JSONB NOT NULL
);
