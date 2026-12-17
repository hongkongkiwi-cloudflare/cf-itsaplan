-- Document collaboration, assets and access controls.
ALTER TABLE document ADD COLUMN is_private INTEGER NOT NULL DEFAULT 0;
ALTER TABLE document ADD COLUMN owner_user_id TEXT REFERENCES "user"(id) ON DELETE SET NULL;
ALTER TABLE document ADD COLUMN is_locked INTEGER NOT NULL DEFAULT 0;
UPDATE document SET owner_user_id = created_by_user_id WHERE owner_user_id IS NULL;

CREATE TABLE IF NOT EXISTS document_member (
  document_id INTEGER NOT NULL REFERENCES document(id) ON DELETE CASCADE,
  user_id TEXT NOT NULL REFERENCES "user"(id) ON DELETE CASCADE,
  PRIMARY KEY (document_id, user_id)
);

CREATE TABLE IF NOT EXISTS document_collab (
  document_id INTEGER PRIMARY KEY REFERENCES document(id) ON DELETE CASCADE,
  epoch TEXT NOT NULL,
  version INTEGER NOT NULL DEFAULT 0,
  updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE TABLE IF NOT EXISTS document_step (
  document_id INTEGER NOT NULL REFERENCES document(id) ON DELETE CASCADE,
  version INTEGER NOT NULL,
  client_id TEXT NOT NULL,
  step TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  PRIMARY KEY (document_id, version)
);

CREATE TABLE IF NOT EXISTS document_asset (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  public_id TEXT NOT NULL UNIQUE,
  document_id INTEGER NOT NULL REFERENCES document(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  content_type TEXT NOT NULL DEFAULT 'application/octet-stream',
  size INTEGER NOT NULL DEFAULT 0,
  r2_key TEXT NOT NULL,
  uploaded_by_user_id TEXT REFERENCES "user"(id) ON DELETE SET NULL,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE INDEX IF NOT EXISTS document_asset_document_idx ON document_asset(document_id);
