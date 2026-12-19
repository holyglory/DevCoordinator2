-- Only a trusted local publisher can establish a return address. Do not
-- expose runtime identifiers in the sketch, its public history, or captions.
CREATE TABLE sketch_conversations (
    batch_id TEXT PRIMARY KEY REFERENCES sketch_batches(batch_id) ON DELETE CASCADE,
    owner_uid BIGINT NOT NULL,
    thread_id TEXT NOT NULL
);

ALTER TABLE telegram_agent_inbox ADD COLUMN sketch_context JSONB;

-- Sent outbox rows are removed. A reply still needs its exact prior question.
CREATE TABLE telegram_sketch_reply_routes (
    outbox_id BIGINT PRIMARY KEY,
    chat_id BIGINT NOT NULL,
    batch_id TEXT NOT NULL,
    telegram_message_id BIGINT,
    update_id BIGINT NOT NULL,
    prompt_text TEXT NOT NULL,
    UNIQUE (chat_id, telegram_message_id),
    FOREIGN KEY (chat_id, batch_id) REFERENCES telegram_sketch_albums(chat_id, batch_id) ON DELETE CASCADE
);

-- A reply and its handoff commit together. Drop the private body on delivery.
-- Unlinking the chat invalidates queued work even across daemon restarts.
CREATE TABLE sketch_conversation_deliveries (
    update_id BIGINT PRIMARY KEY,
    batch_id TEXT NOT NULL REFERENCES sketch_conversations(batch_id) ON DELETE CASCADE,
    chat_id BIGINT NOT NULL,
    body TEXT,
    created_at TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_attempt TIMESTAMPTZ NOT NULL DEFAULT now(),
    first_send_at TIMESTAMPTZ,
    delivered_at TIMESTAMPTZ,
    FOREIGN KEY (chat_id, batch_id) REFERENCES telegram_sketch_albums(chat_id, batch_id) ON DELETE CASCADE
);
CREATE INDEX sketch_conversation_pending ON sketch_conversation_deliveries(next_attempt, update_id)
    WHERE body IS NOT NULL;
