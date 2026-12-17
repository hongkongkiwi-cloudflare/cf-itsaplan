-- Import issue id map for resolving relations across batches.
CREATE TABLE IF NOT EXISTS import_issue_ref (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  import_job_id INTEGER NOT NULL REFERENCES import_job(id) ON DELETE CASCADE,
  external_id TEXT NOT NULL,
  issue_id INTEGER NOT NULL REFERENCES issue(id) ON DELETE CASCADE,
  UNIQUE (import_job_id, external_id)
);
