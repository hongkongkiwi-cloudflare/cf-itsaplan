-- General webhook support and email templates.

ALTER TABLE webhook ADD COLUMN name TEXT NOT NULL DEFAULT '';

CREATE TABLE IF NOT EXISTS email_template (
  key TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  subject TEXT NOT NULL,
  body TEXT NOT NULL,
  enabled INTEGER NOT NULL DEFAULT 1,
  updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

INSERT OR IGNORE INTO email_template (key, name, subject, body) VALUES
  ('notification', 'Issue notifications', '{{title}}', '{{body}}'),
  ('verify_email', 'Verify email', 'Verify your email', 'Hello {{name}},

Verify your email address: {{link}}

The link expires in 24 hours.'),
  ('password_reset', 'Password reset', 'Reset your password', 'Hello {{name}},

Reset your password: {{link}}

The link expires in 1 hour.'),
  ('magic_link', 'Magic sign-in link', 'Sign in to It''s a Plan', 'Hello {{name}},

Sign in to It''s a Plan: {{link}}

The link expires in 15 minutes and works once.'),
  ('invite', 'Project invite', 'You are invited to {{project}}', 'Hello,

{{inviter}} invited you to join {{project}} in {{workspace}}.

Accept the invite: {{link}}');
