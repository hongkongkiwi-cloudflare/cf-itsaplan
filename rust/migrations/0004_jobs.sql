-- Project workflow settings for background jobs (auto-archive thresholds, subtasks, estimates, checklists).

CREATE TABLE IF NOT EXISTS project_setting (
  project_id INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
  key TEXT NOT NULL,
  value TEXT NOT NULL DEFAULT '{}',
  PRIMARY KEY (project_id, key)
);
