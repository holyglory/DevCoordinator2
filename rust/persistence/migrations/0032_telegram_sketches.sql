-- A published set is private even if its repository has public deployments.
-- Use the same private administrator and chat allowlist as the agent.
CREATE VIEW telegram_sketch_owners AS
SELECT c.chat_id, c.linked_at, u.user_id, u.email
FROM telegram_chats c
JOIN users u ON u.email=c.email AND u.administrator=1
JOIN agent_runtime_settings s ON s.singleton=1 AND s.enabled
WHERE c.chat_id>0 AND
      (s.chat_allowlist='[]'::jsonb OR s.chat_allowlist @> jsonb_build_array(c.chat_id));

-- While queued, the outbox owns the row, including expiry and unlink cleanup.
-- Once sent, the three Telegram message IDs replace the outbox reference.
CREATE TABLE telegram_sketch_albums (
  chat_id BIGINT NOT NULL CHECK (chat_id>0),
  owner_id TEXT NOT NULL,
  linked_at TEXT NOT NULL,
  batch_id TEXT NOT NULL REFERENCES sketch_batches(batch_id),
  surface_id TEXT NOT NULL,
  revision BIGINT NOT NULL CHECK (revision>0),
  pending_outbox_id BIGINT UNIQUE REFERENCES telegram_outbox(message_id) ON DELETE CASCADE,
  message_ids JSONB,
  last_reply_update_id BIGINT,
  PRIMARY KEY (chat_id,batch_id),
  CHECK ((pending_outbox_id IS NOT NULL AND message_ids IS NULL) OR
         (pending_outbox_id IS NULL AND message_ids IS NOT NULL AND
          jsonb_typeof(message_ids)='array' AND jsonb_array_length(message_ids)=3))
);
