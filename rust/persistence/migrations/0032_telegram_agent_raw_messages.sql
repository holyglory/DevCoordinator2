-- Retain structured Telegram message kinds for installations that already
-- applied the initial agent inbox migration.
ALTER TABLE telegram_agent_inbox
  ADD COLUMN IF NOT EXISTS raw_json JSONB NOT NULL DEFAULT '{}'::jsonb;
