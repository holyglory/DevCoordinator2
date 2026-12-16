-- Existing keys and keys imported from an older authority use the default
-- display name until renamed. Neither the digest nor the revision changes.
ALTER TABLE agent_hub_settings ADD COLUMN key_name TEXT
    CHECK (char_length(key_name) BETWEEN 1 AND 80);

-- Console senders have no agent identity. The stored retry ID already
-- incorporates the authenticated caller, leaving the room as its scope.
CREATE UNIQUE INDEX agent_hub_console_retry ON agent_hub_messages(room_id,client_message_id)
    WHERE sender_agent_id IS NULL AND client_message_id IS NOT NULL;
