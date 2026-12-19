-- Keep a choice per provider across global harness switches. An absent row
-- uses the installation default, including on upgrade of a running agent.
CREATE TABLE agent_runtime_models (
    provider TEXT PRIMARY KEY CHECK (provider IN ('codex', 'claude', 'antigravity')),
    model TEXT NOT NULL CHECK (length(model) BETWEEN 1 AND 160),
    effort TEXT CHECK (length(effort) BETWEEN 1 AND 80),
    CHECK ((provider = 'antigravity') = (effort IS NULL))
);
