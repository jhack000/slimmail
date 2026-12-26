-- Mail imported from another program lives only on this computer. Its folders
-- are never synced, and what is done to it is never sent to the server.
ALTER TABLE folders ADD COLUMN local_only INTEGER NOT NULL DEFAULT 0;

CREATE TABLE imported_messages (
    message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    dedupe_key TEXT NOT NULL,
    UNIQUE(account_id, dedupe_key)
);

-- An action on imported mail is complete once it is applied here. Left
-- pending, the queue would look for the message on the server, and could find
-- and change another copy of it.
CREATE TRIGGER finish_imported_mail_action AFTER INSERT ON pending_actions
WHEN NEW.kind NOT IN ('send','file_sent')
    AND EXISTS (SELECT 1 FROM imported_messages WHERE message_id=NEW.message_id)
BEGIN
    UPDATE pending_actions SET state='done', finished_at=NEW.created_at WHERE id=NEW.id;
END;

-- While the server has the same message, show that copy. The imported one
-- stays stored and shows again if the server's goes away.
DROP VIEW visible_messages;
CREATE VIEW visible_messages AS
SELECT m.* FROM messages m WHERE NOT EXISTS (
    SELECT 1 FROM pending_actions p
    WHERE p.kind='delete_permanently' AND p.state IN ('pending','inflight')
      AND p.account_id=m.account_id AND p.message_id=m.id
) AND NOT EXISTS (
    SELECT 1 FROM reset_message_rows r WHERE r.message_id=m.id AND r.retired=1
) AND NOT EXISTS (
    SELECT 1 FROM imported_messages i CROSS JOIN messages t
    WHERE i.message_id=m.id AND t.account_id=m.account_id AND t.message_id=m.message_id
      AND NOT EXISTS (SELECT 1 FROM imported_messages o WHERE o.message_id=t.id)
);
