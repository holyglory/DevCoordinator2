-- Accounting has no repository, checkout, branch, access or cleanup identity.
-- Only an existing project may own these observations.
CREATE TABLE project_bare_worktrees (
    project_id TEXT NOT NULL REFERENCES projects(project_id),
    observation_id TEXT NOT NULL,
    absolute_path TEXT NOT NULL CHECK (length(absolute_path) BETWEEN 1 AND 4096),
    binding JSONB NOT NULL,
    observation JSONB NOT NULL,
    PRIMARY KEY (project_id, observation_id),
    UNIQUE (project_id, absolute_path)
);
