-- Each private upload is scoped to the authenticated local sender, the
-- original link and one request. A receipt outlives its outbox row and bytes.
CREATE TABLE telegram_file_transfers (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    sender_uid BIGINT NOT NULL,
    sender_thread TEXT,
    request_key TEXT NOT NULL CHECK(length(request_key) BETWEEN 1 AND 96),
    chat_id BIGINT NOT NULL CHECK(chat_id>0),
    owner_id TEXT NOT NULL,
    linked_at TEXT NOT NULL,
    created_at TEXT NOT NULL,
    manifest_sha256 TEXT NOT NULL,
    expected_sha256 TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('photo','audio','video','voice','video_note','animation','sticker','document')),
    filename TEXT,
    caption TEXT,
    byte_size BIGINT NOT NULL CHECK(byte_size BETWEEN 1 AND 52428800),
    received BIGINT NOT NULL DEFAULT 0 CHECK(received BETWEEN 0 AND byte_size),
    state TEXT NOT NULL DEFAULT 'uploading' CHECK(state IN ('uploading','queued','sending','accepted','failed','unconfirmed')),
    send_deadline TEXT,
    message_id BIGINT CHECK(message_id>0),
    reason TEXT CHECK(reason IN ('rejected','expired','access_changed','content_mismatch','delivery_uncertain','capacity')),
    UNIQUE(request_key),
    UNIQUE(chat_id,message_id),
    CHECK((state='accepted')=(message_id IS NOT NULL)),
    CHECK((state IN ('failed','unconfirmed'))=(reason IS NOT NULL)),
    CHECK((state='sending')=(send_deadline IS NOT NULL))
);
CREATE INDEX telegram_files_active ON telegram_file_transfers(created_at)
    WHERE state IN ('uploading','queued','sending');
CREATE INDEX telegram_files_terminal ON telegram_file_transfers(created_at)
    WHERE state IN ('accepted','failed','unconfirmed');
CREATE TABLE telegram_file_chunks (
    transfer_id BIGINT NOT NULL REFERENCES telegram_file_transfers(id) ON DELETE CASCADE,
    position BIGINT NOT NULL CHECK(position>=0 AND position%32768=0),
    content BYTEA NOT NULL CHECK(length(content) BETWEEN 1 AND 32768),
    PRIMARY KEY (transfer_id,position)
);

-- A file can never fall through to ordinary sendMessage, even if its queue
-- entry is evicted by the existing age, capacity or unlink safeguards.
ALTER TABLE telegram_outbox ADD COLUMN file_transfer_id BIGINT UNIQUE
    REFERENCES telegram_file_transfers(id) ON DELETE CASCADE;
CREATE FUNCTION dc2_discard_telegram_file() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE telegram_file_transfers SET
      state=CASE WHEN state='sending' THEN 'unconfirmed' ELSE 'failed' END,
      reason=CASE WHEN state='sending' THEN 'delivery_uncertain' ELSE 'capacity' END,
      send_deadline=NULL,filename=NULL,caption=NULL
    WHERE id=OLD.file_transfer_id AND state IN ('queued','sending');
    DELETE FROM telegram_file_chunks WHERE transfer_id=OLD.file_transfer_id;
    RETURN OLD;
END $$;
CREATE TRIGGER dc2_telegram_file_eviction AFTER DELETE ON telegram_outbox
    FOR EACH ROW WHEN (OLD.file_transfer_id IS NOT NULL)
    EXECUTE FUNCTION dc2_discard_telegram_file();
