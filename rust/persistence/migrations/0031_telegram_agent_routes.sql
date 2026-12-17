-- The latest hub route for each Telegram chat lets replies reach the same
-- room after a daemon restart while keeping the route opaque to Telegram.
CREATE TABLE IF NOT EXISTS telegram_agent_routes (
  chat_id BIGINT PRIMARY KEY,
  room_id TEXT NOT NULL,
  source_agent_id TEXT NOT NULL,
  source_display_name TEXT NOT NULL,
  source_project TEXT,
  updated_at TEXT NOT NULL
);
