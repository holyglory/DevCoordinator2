-- One installation-owned agent configuration and one resumable conversation.
-- Provider credentials and media bytes remain outside the authority metadata.
CREATE TABLE IF NOT EXISTS agent_runtime_settings (
  singleton BIGINT PRIMARY KEY CHECK(singleton=1),
  revision BIGINT NOT NULL DEFAULT 0,
  enabled BOOLEAN NOT NULL DEFAULT TRUE,
  provider TEXT NOT NULL CHECK(provider IN ('codex','claude','antigravity')),
  execution_uid BIGINT NOT NULL CHECK(execution_uid>0),
  working_directory TEXT NOT NULL,
  chat_allowlist JSONB NOT NULL DEFAULT '[]'::jsonb,
  event_filters JSONB NOT NULL DEFAULT '[]'::jsonb,
  updated_at TEXT NOT NULL,
  updated_by TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS agent_runtime_session (
  singleton BIGINT PRIMARY KEY CHECK(singleton=1),
  provider TEXT NOT NULL CHECK(provider IN ('codex','claude','antigravity')),
  provider_session_id TEXT,
  telegram_update_offset BIGINT NOT NULL DEFAULT 0 CHECK(telegram_update_offset>=0),
  event_cursor BIGINT NOT NULL DEFAULT 0 CHECK(event_cursor>=0),
  active_request_id TEXT,
  status TEXT NOT NULL DEFAULT 'stopped' CHECK(status IN ('stopped','starting','running','waiting','failed')),
  last_error TEXT,
  updated_at TEXT NOT NULL
);

INSERT INTO agent_runtime_settings(singleton,revision,enabled,provider,execution_uid,working_directory,chat_allowlist,event_filters,updated_at,updated_by)
VALUES(1,0,TRUE,'codex',1,'/','[]'::jsonb,'[]'::jsonb,'1970-01-01T00:00:00Z','migration')
ON CONFLICT(singleton) DO NOTHING;

INSERT INTO agent_runtime_session(singleton,provider,updated_at)
VALUES(1,'codex','1970-01-01T00:00:00Z')
ON CONFLICT(singleton) DO NOTHING;
