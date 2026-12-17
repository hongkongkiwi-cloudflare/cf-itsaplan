-- Core schema for the Cloudflare-native Rust port.
-- Dialect: SQLite (Cloudflare D1). Timestamps are ISO-8601 UTC strings.

CREATE TABLE IF NOT EXISTS "user" (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  email TEXT NOT NULL UNIQUE,
  email_verified INTEGER NOT NULL DEFAULT 0,
  image TEXT,
  username TEXT UNIQUE,
  role TEXT NOT NULL DEFAULT 'user' CHECK (role IN ('god', 'user')),
  password_hash TEXT NOT NULL DEFAULT '',
  deactivated INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE TABLE IF NOT EXISTS session (
  id TEXT PRIMARY KEY,
  token_hash TEXT NOT NULL UNIQUE,
  user_id TEXT NOT NULL REFERENCES "user"(id) ON DELETE CASCADE,
  expires_at TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE INDEX IF NOT EXISTS session_user_idx ON session(user_id);

CREATE TABLE IF NOT EXISTS api_key (
  id TEXT PRIMARY KEY,
  user_id TEXT NOT NULL REFERENCES "user"(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  key_prefix TEXT NOT NULL,
  key_hash TEXT NOT NULL UNIQUE,
  last_used_at TEXT,
  expires_at TEXT,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE INDEX IF NOT EXISTS api_key_user_idx ON api_key(user_id);

CREATE TABLE IF NOT EXISTS workspace (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  name TEXT NOT NULL,
  slug TEXT NOT NULL UNIQUE,
  color TEXT,
  team_creation TEXT NOT NULL DEFAULT 'owner' CHECK (team_creation IN ('owner', 'managers', 'members')),
  sharing_enabled INTEGER NOT NULL DEFAULT 1,
  sharing_teams_only INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE TABLE IF NOT EXISTS workspace_manager (
  workspace_id INTEGER NOT NULL REFERENCES workspace(id) ON DELETE CASCADE,
  user_id TEXT NOT NULL REFERENCES "user"(id) ON DELETE CASCADE,
  role TEXT NOT NULL DEFAULT 'admin' CHECK (role IN ('owner', 'admin')),
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  PRIMARY KEY (workspace_id, user_id)
);
CREATE INDEX IF NOT EXISTS workspace_manager_user_idx ON workspace_manager(user_id);

CREATE TABLE IF NOT EXISTS team (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  workspace_id INTEGER NOT NULL REFERENCES workspace(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  slug TEXT UNIQUE,
  mcp_enabled INTEGER NOT NULL DEFAULT 1,
  team_cycles INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE INDEX IF NOT EXISTS team_workspace_idx ON team(workspace_id);

CREATE TABLE IF NOT EXISTS team_member (
  team_id INTEGER NOT NULL REFERENCES team(id) ON DELETE CASCADE,
  user_id TEXT NOT NULL REFERENCES "user"(id) ON DELETE CASCADE,
  role TEXT NOT NULL DEFAULT 'member' CHECK (role IN ('owner', 'manager', 'member')),
  source TEXT NOT NULL DEFAULT 'invite' CHECK (source IN ('invite', 'scim')),
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  PRIMARY KEY (team_id, user_id)
);
CREATE INDEX IF NOT EXISTS team_member_user_idx ON team_member(user_id);

CREATE TABLE IF NOT EXISTS project (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  team_id INTEGER NOT NULL REFERENCES team(id) ON DELETE CASCADE,
  key TEXT NOT NULL,
  name TEXT NOT NULL,
  description TEXT NOT NULL DEFAULT '',
  next_sequence INTEGER NOT NULL DEFAULT 1,
  mcp_enabled INTEGER NOT NULL DEFAULT 0,
  cycles_enabled INTEGER NOT NULL DEFAULT 1,
  initiatives_enabled INTEGER NOT NULL DEFAULT 1,
  subtasks_enabled INTEGER NOT NULL DEFAULT 1,
  archived_at TEXT,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  UNIQUE (team_id, key)
);

CREATE TABLE IF NOT EXISTS project_role (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  project_id INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  permissions TEXT NOT NULL DEFAULT '[]',
  is_default INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  UNIQUE (project_id, name)
);

CREATE TABLE IF NOT EXISTS project_member (
  project_id INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
  user_id TEXT NOT NULL REFERENCES "user"(id) ON DELETE CASCADE,
  role TEXT NOT NULL DEFAULT 'member' CHECK (role IN ('owner', 'member')),
  role_id INTEGER REFERENCES project_role(id) ON DELETE SET NULL,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  PRIMARY KEY (project_id, user_id)
);
CREATE INDEX IF NOT EXISTS project_member_user_idx ON project_member(user_id);

CREATE TABLE IF NOT EXISTS "column" (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  project_id INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  position REAL NOT NULL DEFAULT 0,
  state_type TEXT NOT NULL DEFAULT 'unstarted'
    CHECK (state_type IN ('backlog', 'unstarted', 'started', 'completed', 'canceled')),
  wip_limit INTEGER,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE INDEX IF NOT EXISTS column_project_idx ON "column"(project_id);

CREATE TABLE IF NOT EXISTS issue_type (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  project_id INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  icon TEXT NOT NULL DEFAULT 'circle',
  color TEXT NOT NULL DEFAULT '#6b7280',
  position REAL NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE TABLE IF NOT EXISTS label (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  project_id INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  color TEXT NOT NULL DEFAULT '#6b7280',
  position REAL NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE TABLE IF NOT EXISTS cycle (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  project_id INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  number INTEGER NOT NULL DEFAULT 1,
  starts_at TEXT,
  ends_at TEXT,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE TABLE IF NOT EXISTS initiative (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  workspace_id INTEGER NOT NULL REFERENCES workspace(id) ON DELETE CASCADE,
  title TEXT NOT NULL,
  description TEXT NOT NULL DEFAULT '',
  status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'planned', 'completed', 'canceled')),
  position REAL NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE TABLE IF NOT EXISTS issue (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  project_id INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
  sequence_number INTEGER NOT NULL,
  type_id INTEGER REFERENCES issue_type(id) ON DELETE SET NULL,
  column_id INTEGER NOT NULL REFERENCES "column"(id),
  parent_id INTEGER REFERENCES issue(id) ON DELETE SET NULL,
  cycle_id INTEGER REFERENCES cycle(id) ON DELETE SET NULL,
  initiative_id INTEGER REFERENCES initiative(id) ON DELETE SET NULL,
  title TEXT NOT NULL,
  description TEXT NOT NULL DEFAULT '',
  priority TEXT CHECK (priority IN ('none', 'low', 'medium', 'high', 'urgent')),
  estimate_points REAL,
  estimate_minutes INTEGER,
  assignee_user_id TEXT REFERENCES "user"(id) ON DELETE SET NULL,
  delegate_user_id TEXT REFERENCES "user"(id) ON DELETE SET NULL,
  created_by_user_id TEXT REFERENCES "user"(id) ON DELETE SET NULL,
  start_date TEXT,
  due_date TEXT,
  position REAL NOT NULL DEFAULT 0,
  archived_at TEXT,
  status_since TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  UNIQUE (project_id, sequence_number)
);
CREATE INDEX IF NOT EXISTS issue_project_idx ON issue(project_id);
CREATE INDEX IF NOT EXISTS issue_column_idx ON issue(column_id);
CREATE INDEX IF NOT EXISTS issue_assignee_idx ON issue(assignee_user_id);

CREATE TABLE IF NOT EXISTS issue_label (
  issue_id INTEGER NOT NULL REFERENCES issue(id) ON DELETE CASCADE,
  label_id INTEGER NOT NULL REFERENCES label(id) ON DELETE CASCADE,
  PRIMARY KEY (issue_id, label_id)
);

CREATE TABLE IF NOT EXISTS issue_comment (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  issue_id INTEGER NOT NULL REFERENCES issue(id) ON DELETE CASCADE,
  author_user_id TEXT REFERENCES "user"(id) ON DELETE SET NULL,
  body TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE INDEX IF NOT EXISTS issue_comment_issue_idx ON issue_comment(issue_id);

CREATE TABLE IF NOT EXISTS issue_activity (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  issue_id INTEGER NOT NULL REFERENCES issue(id) ON DELETE CASCADE,
  actor_user_id TEXT REFERENCES "user"(id) ON DELETE SET NULL,
  action TEXT NOT NULL,
  subject TEXT,
  payload TEXT,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE INDEX IF NOT EXISTS issue_activity_issue_idx ON issue_activity(issue_id);

CREATE TABLE IF NOT EXISTS issue_link (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  issue_id INTEGER NOT NULL REFERENCES issue(id) ON DELETE CASCADE,
  target_issue_id INTEGER NOT NULL REFERENCES issue(id) ON DELETE CASCADE,
  kind TEXT NOT NULL CHECK (kind IN ('blocks', 'relates', 'duplicates')),
  created_by_user_id TEXT REFERENCES "user"(id) ON DELETE SET NULL,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  UNIQUE (issue_id, target_issue_id, kind)
);

CREATE TABLE IF NOT EXISTS view (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  project_id INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  filters TEXT NOT NULL DEFAULT '{}',
  is_private INTEGER NOT NULL DEFAULT 0,
  created_by_user_id TEXT REFERENCES "user"(id) ON DELETE SET NULL,
  position REAL NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE TABLE IF NOT EXISTS share_link (
  token TEXT PRIMARY KEY,
  resource_type TEXT NOT NULL CHECK (resource_type IN ('issue')),
  resource_id INTEGER NOT NULL,
  created_by_user_id TEXT REFERENCES "user"(id) ON DELETE SET NULL,
  expires_at TEXT,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE TABLE IF NOT EXISTS attachment (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  public_id TEXT NOT NULL UNIQUE,
  issue_id INTEGER NOT NULL REFERENCES issue(id) ON DELETE CASCADE,
  project_id INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  content_type TEXT NOT NULL DEFAULT 'application/octet-stream',
  size INTEGER NOT NULL DEFAULT 0,
  r2_key TEXT NOT NULL,
  uploaded_by_user_id TEXT REFERENCES "user"(id) ON DELETE SET NULL,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE TABLE IF NOT EXISTS invite (
  token TEXT PRIMARY KEY,
  project_id INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
  email TEXT NOT NULL,
  role TEXT NOT NULL DEFAULT 'member' CHECK (role IN ('owner', 'member')),
  invited_by_user_id TEXT REFERENCES "user"(id) ON DELETE SET NULL,
  status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'accepted', 'rejected')),
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE TABLE IF NOT EXISTS webhook (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  project_id INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
  url TEXT NOT NULL,
  secret TEXT NOT NULL,
  events TEXT NOT NULL DEFAULT '["issue.created","issue.updated","comment.created"]',
  enabled INTEGER NOT NULL DEFAULT 1,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE TABLE IF NOT EXISTS revision (
  scope TEXT PRIMARY KEY,
  project_id INTEGER,
  rev INTEGER NOT NULL DEFAULT 0
);

-- Revision triggers: every client-visible write bumps the counters the sync
-- endpoint serves. Clients compare counters for equality only.

CREATE TRIGGER IF NOT EXISTS issue_rev_insert AFTER INSERT ON issue BEGIN
  INSERT INTO revision (scope, project_id, rev) VALUES ('board:' || NEW.project_id, NEW.project_id, 1)
    ON CONFLICT(scope) DO UPDATE SET rev = rev + 1;
  INSERT INTO revision (scope, project_id, rev) VALUES ('issue:' || NEW.id, NEW.project_id, 1)
    ON CONFLICT(scope) DO UPDATE SET rev = rev + 1;
END;

CREATE TRIGGER IF NOT EXISTS issue_rev_update AFTER UPDATE ON issue BEGIN
  INSERT INTO revision (scope, project_id, rev) VALUES ('board:' || NEW.project_id, NEW.project_id, 1)
    ON CONFLICT(scope) DO UPDATE SET rev = rev + 1;
  INSERT INTO revision (scope, project_id, rev) VALUES ('issue:' || NEW.id, NEW.project_id, 1)
    ON CONFLICT(scope) DO UPDATE SET rev = rev + 1;
END;

CREATE TRIGGER IF NOT EXISTS issue_rev_delete AFTER DELETE ON issue BEGIN
  INSERT INTO revision (scope, project_id, rev) VALUES ('board:' || OLD.project_id, OLD.project_id, 1)
    ON CONFLICT(scope) DO UPDATE SET rev = rev + 1;
  INSERT INTO revision (scope, project_id, rev) VALUES ('issue:' || OLD.id, OLD.project_id, 1)
    ON CONFLICT(scope) DO UPDATE SET rev = rev + 1;
END;

CREATE TRIGGER IF NOT EXISTS issue_comment_rev_insert AFTER INSERT ON issue_comment BEGIN
  INSERT INTO revision (scope, project_id, rev)
    SELECT 'issue:' || NEW.issue_id, project_id, 1 FROM issue WHERE id = NEW.issue_id
    ON CONFLICT(scope) DO UPDATE SET rev = rev + 1;
END;

CREATE TRIGGER IF NOT EXISTS issue_comment_rev_delete AFTER DELETE ON issue_comment BEGIN
  INSERT INTO revision (scope, project_id, rev)
    SELECT 'issue:' || OLD.issue_id, project_id, 1 FROM issue WHERE id = OLD.issue_id
    ON CONFLICT(scope) DO UPDATE SET rev = rev + 1;
END;

CREATE TRIGGER IF NOT EXISTS issue_label_rev_insert AFTER INSERT ON issue_label BEGIN
  INSERT INTO revision (scope, project_id, rev)
    SELECT 'issue:' || NEW.issue_id, project_id, 1 FROM issue WHERE id = NEW.issue_id
    ON CONFLICT(scope) DO UPDATE SET rev = rev + 1;
  INSERT INTO revision (scope, project_id, rev)
    SELECT 'board:' || project_id, project_id, 1 FROM issue WHERE id = NEW.issue_id
    ON CONFLICT(scope) DO UPDATE SET rev = rev + 1;
END;

CREATE TRIGGER IF NOT EXISTS issue_label_rev_delete AFTER DELETE ON issue_label BEGIN
  INSERT INTO revision (scope, project_id, rev)
    SELECT 'issue:' || OLD.issue_id, project_id, 1 FROM issue WHERE id = OLD.issue_id
    ON CONFLICT(scope) DO UPDATE SET rev = rev + 1;
  INSERT INTO revision (scope, project_id, rev)
    SELECT 'board:' || project_id, project_id, 1 FROM issue WHERE id = OLD.issue_id
    ON CONFLICT(scope) DO UPDATE SET rev = rev + 1;
END;
