-- Bind an address only at an authenticated local send. A room, subscriber,
-- label or historical JSON document is never a Codex address.
CREATE TABLE telegram_hub_origins (
    message_id TEXT PRIMARY KEY REFERENCES agent_hub_messages(message_id) ON DELETE CASCADE,
    owner_uid BIGINT NOT NULL,
    thread_id TEXT NOT NULL,
    sender_membership BIGINT NOT NULL REFERENCES agent_hub_room_members(rowid) ON DELETE CASCADE,
    relay_membership BIGINT NOT NULL REFERENCES agent_hub_room_members(rowid) ON DELETE CASCADE
);

ALTER TABLE telegram_agent_routes ADD COLUMN hub_message TEXT
    REFERENCES telegram_hub_origins(message_id) ON DELETE CASCADE;
ALTER TABLE agent_runtime_notifications ADD COLUMN origin_uid BIGINT, ADD COLUMN origin_thread TEXT;
ALTER TABLE telegram_agent_inbox ADD COLUMN reply_handled BOOLEAN NOT NULL DEFAULT false;

-- The history row pins chat, Telegram message ID and link generation. A
-- private follow-up can inherit the same origin, never an arbitrary thread.
CREATE TABLE telegram_codex_routes (
    history_id BIGINT PRIMARY KEY REFERENCES telegram_history(history_id) ON DELETE CASCADE,
    owner_uid BIGINT NOT NULL,
    thread_id TEXT NOT NULL,
    hub_message TEXT REFERENCES telegram_hub_origins(message_id) ON DELETE CASCADE
);

-- Share ordering, replay protection and confirmation with pre-upgrade sketch
-- deliveries. Their keys and first_send_at timestamps must not change.
ALTER TABLE sketch_conversation_deliveries
    ALTER COLUMN batch_id DROP NOT NULL,
    ADD COLUMN route_history_id BIGINT REFERENCES telegram_codex_routes(history_id) ON DELETE CASCADE,
    ADD CHECK ((batch_id IS NULL) <> (route_history_id IS NULL));

CREATE VIEW telegram_delivery_targets AS
SELECT d.update_id,COALESCE(c.owner_uid,r.owner_uid) AS owner_uid,
       COALESCE(c.thread_id,r.thread_id) AS thread_id
FROM sketch_conversation_deliveries d
LEFT JOIN sketch_conversations c USING(batch_id)
LEFT JOIN telegram_codex_routes r ON r.history_id=d.route_history_id;

CREATE VIEW telegram_authorized_routes AS
SELECT r.*,h.chat_id,h.message_id,h.outbox_id,h.owner_id,h.linked_at,m.room_id
FROM telegram_codex_routes r
JOIN telegram_visible_history h USING(history_id)
LEFT JOIN agent_hub_messages m ON m.message_id=r.hub_message
WHERE h.owner_chat=h.chat_id AND h.chat_id>0 AND h.status='sent'
  AND NOT EXISTS (SELECT 1 FROM agent_runtime_session s
                  WHERE s.provider='codex' AND s.provider_session_id=r.thread_id)
  AND (r.hub_message IS NULL OR EXISTS (
      SELECT 1 FROM agent_hub_rooms room
      JOIN agent_hub_agents sender ON sender.agent_id=m.sender_agent_id
      JOIN telegram_agent_routes a ON a.room_id=room.room_id AND a.outbox_id=h.outbox_id
      WHERE a.hub_message=r.hub_message AND room.room_id=m.room_id AND room.space='private' AND room.archived_at IS NULL
        AND sender.state!='unregistered' AND a.chat_id=h.chat_id AND a.telegram_message_id=h.message_id
  ));
