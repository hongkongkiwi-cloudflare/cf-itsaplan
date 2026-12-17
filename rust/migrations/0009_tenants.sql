-- Multi-tenant registry. Tenant rows and host mappings live in the shared DB.
-- Each tenant resolves to the shared DB, a named D1 binding, or a remote D1
-- database reached through the Cloudflare API.

CREATE TABLE IF NOT EXISTS tenant (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  mode TEXT NOT NULL DEFAULT 'shared' CHECK (mode IN ('shared', 'binding', 'remote')),
  binding_name TEXT,
  database_id TEXT,
  storage_used_bytes INTEGER NOT NULL DEFAULT 0,
  storage_limit_bytes INTEGER NOT NULL DEFAULT 10737418240,
  storage_status TEXT NOT NULL DEFAULT 'ok' CHECK (storage_status IN ('ok', 'warning', 'critical', 'full')),
  storage_checked_at TEXT,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE TABLE IF NOT EXISTS tenant_host (
  host TEXT PRIMARY KEY,
  tenant_id TEXT NOT NULL REFERENCES tenant(id) ON DELETE CASCADE,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE INDEX IF NOT EXISTS tenant_host_tenant_idx ON tenant_host(tenant_id);

INSERT OR IGNORE INTO tenant (id, name, mode) VALUES ('default', 'Default', 'shared');
