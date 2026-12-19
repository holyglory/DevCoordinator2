-- A report holds one fallback outbox message per original recipient. A
-- review can replace those messages, never supply new delivery addresses.
ALTER TABLE agent_runtime_notifications
    ADD COLUMN ready_at TEXT,
    ADD COLUMN ask_agent BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN claimed BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN batch_key TEXT;
CREATE INDEX telegram_notification_batches ON agent_runtime_notifications(batch_key)
    WHERE batch_key IS NOT NULL AND NOT claimed;
ALTER TABLE telegram_outbox
    ADD COLUMN notification_id BIGINT REFERENCES agent_runtime_notifications(notification_id) ON DELETE SET NULL,
    ADD COLUMN subscriber_bindings JSONB;
CREATE INDEX telegram_notification_messages ON telegram_outbox(notification_id)
    WHERE notification_id IS NOT NULL;

-- A subscription is valid only for the same link, user and subscription
-- generation. Re-evaluate the viewer grant at delivery, including on retry.
CREATE VIEW telegram_notification_subscribers AS
SELECT s.chat_id,s.scope,jsonb_build_object('subscription',s.rowid,'chat',c.rowid,
    'link',c.linked_at,'user',u.user_id) AS binding
FROM telegram_subscriptions s
JOIN telegram_chats c ON c.chat_id=s.chat_id
JOIN users u ON u.email=c.email
WHERE u.administrator=1 OR EXISTS (
    SELECT 1 FROM grants g
    LEFT JOIN deployments d ON d.deployment_id=g.deployment_id
    LEFT JOIN observed_deployments o ON o.observed_deployment_id=g.deployment_id
    WHERE g.user_id=u.user_id AND g.role IN ('viewer','operator','administrator')
      AND s.scope IN ('deployment:'||g.deployment_id,
                      'repository:'||d.repository_id,'repository:'||o.repository_id)
);
