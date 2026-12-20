-- Unreviewed subscriber copies used to become deliverable on a deadline.
-- Retain their audience for the original inbox item, never their timers.
ALTER TABLE agent_runtime_notifications
    ADD COLUMN audience JSONB NOT NULL DEFAULT '[]'::jsonb,
    ADD COLUMN destination TEXT,
    ADD COLUMN review_attempts BIGINT NOT NULL DEFAULT 0;
ALTER TABLE telegram_outbox ADD COLUMN agent_approved BOOLEAN NOT NULL DEFAULT false;
UPDATE agent_runtime_notifications n SET audience=a.recipients
FROM (
    SELECT notification_id, jsonb_agg(jsonb_build_object(
        'chat_id', chat_id, 'bindings', subscriber_bindings) ORDER BY chat_id) AS recipients
    FROM telegram_outbox WHERE notification_id IS NOT NULL AND subscriber_bindings IS NOT NULL
    GROUP BY notification_id
) a WHERE a.notification_id=n.notification_id;
-- Already detached subscriber rows cannot be distinguished from timed-out
-- fallbacks. Quarantine them until ordinary expiry. Explicit text and sketch
-- sends have no subscriber bindings and keep their original delivery state.
DELETE FROM telegram_outbox WHERE notification_id IS NOT NULL;
DELETE FROM agent_runtime_notifications WHERE NOT ask_agent;

-- This mailbox is a separate observer. Reading it cannot acknowledge, claim,
-- resolve or delay a repository agent's own delivery.
CREATE TABLE telegram_repository_inbox (
    seq BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    interrupted BOOLEAN NOT NULL DEFAULT false,
    activation_id TEXT REFERENCES sketch_surface_activations(activation_id) ON DELETE SET NULL,
    message_id TEXT NOT NULL UNIQUE REFERENCES agent_messages(message_id) ON DELETE CASCADE
);
INSERT INTO telegram_repository_inbox(message_id)
    SELECT m.message_id FROM agent_messages m WHERE m.acknowledged_at IS NULL AND NOT EXISTS
       (SELECT 1 FROM review_reminders r WHERE r.message_id=m.message_id AND r.resolved<>0) ORDER BY m.rowid;
CREATE FUNCTION dc2_copy_repository_notice() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO telegram_repository_inbox(message_id) VALUES(NEW.message_id);
    RETURN NEW;
END $$;
CREATE TRIGGER telegram_repository_notice AFTER INSERT ON agent_messages
    FOR EACH ROW WHEN (NEW.acknowledged_at IS NULL) EXECUTE FUNCTION dc2_copy_repository_notice();
