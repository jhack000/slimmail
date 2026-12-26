-- MCP Events: ChatGPT subscribes to new mail over its tunnel and is called
-- back. The signing secrets live in the OS keyring, never here. A row only
-- ever names a message by its local ids, never by anything it says.
CREATE TABLE mcp_event_subs (
  id         TEXT PRIMARY KEY,   -- sub_<hash of url, event, arguments>
  event      TEXT NOT NULL,
  args       TEXT NOT NULL,      -- canonical JSON
  url        TEXT NOT NULL,
  expires_at INTEGER NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE TABLE mcp_event_outbox (
  sub_id     TEXT NOT NULL REFERENCES mcp_event_subs(id) ON DELETE CASCADE,
  event_id   TEXT NOT NULL,
  message_id INTEGER NOT NULL,
  body       TEXT NOT NULL,      -- serialized once, sent byte for byte
  attempts   INTEGER NOT NULL DEFAULT 0,  -- all of them
  retries    INTEGER NOT NULL DEFAULT 0,  -- since the receiver last answered well
  accepted   INTEGER NOT NULL DEFAULT 0,  -- how often it did
  next_at    INTEGER NOT NULL,
  -- open:    pending (to be sent) | sent (accepted, not confirmed as handled)
  -- settled: confirmed | unconfirmed (given up) | failed | dropped
  status     TEXT NOT NULL DEFAULT 'pending',
  result     TEXT,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (sub_id, event_id)
);
CREATE INDEX idx_mcp_event_outbox_due ON mcp_event_outbox(next_at) WHERE status IN ('pending', 'sent');
