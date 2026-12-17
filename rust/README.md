# It's a Plan — Cloudflare Workers (Rust)

A Cloudflare Workers-native Rust implementation of the core It's a Plan issue
tracker. It runs as one Worker written in Rust with:

- **D1** for the relational store (SQLite dialect, migrations in `migrations/`)
- **R2** for issue attachments
- **Workers Static Content** served by the same Worker (embedded `web/` files)
- **Rust `worker` crate 0.9** compiled to `wasm32-unknown-unknown`

The TypeScript monorepo at the repository root stays unchanged. This folder is
the Cloudflare-native rewrite of the tracker core.

## Quick start

```sh
cd rust
bunx wrangler d1 create itsaplan          # copy database_id into wrangler.toml
bunx wrangler r2 bucket create itsaplan-attachments
bunx wrangler d1 migrations apply itsaplan --local
bunx wrangler dev                         # http://localhost:8787
```

For the first local run, create the database and apply migrations:

```sh
bunx wrangler d1 migrations apply itsaplan --local
bunx wrangler dev
```

Open <http://localhost:8787>. The first account created becomes the instance
owner (`user.role = 'god'`). Sign-up creates a personal workspace, a team and a
session cookie. Create a project in the sidebar, then add and move issues on
the board.

## Deploy

```sh
cd rust
bunx wrangler d1 create itsaplan
# put the returned database_id into wrangler.toml
bunx wrangler r2 bucket create itsaplan-attachments
bunx wrangler d1 migrations apply itsaplan --remote
bunx wrangler deploy
```

Set `IMPORT_ENCRYPTION_KEY` as a secret to encrypt stored import credentials.
Set `ALLOWED_ORIGINS` in `wrangler.toml` to the web origins that may send
cookie-authenticated requests. The Worker's own origin is always accepted.
Set `SCIM_TOKEN` to a secret value (`bunx wrangler secret put SCIM_TOKEN`) to
enable SCIM 2.0 provisioning under `/scim/v2`.

The Cron Trigger runs every minute (`[triggers] crons = ["* * * * *"]`). Set
`AI_API_KEY` (and optionally `AI_API_BASE`, `AI_MODEL`) to let queued agent
chat messages run against an OpenAI-compatible chat completions endpoint.
Without it, agent messages stay queued for an external runner using the
`/agent-chats/*` protocol.

## Architecture

| Concern        | Implementation                                                        |
| -------------- | --------------------------------------------------------------------- |
| HTTP entry     | `src/lib.rs`: `#[event(fetch)]`, CSRF origin check, CORS, dispatch    |
| Data           | `src/util.rs`: D1 binding helpers, `Val` binds, JSON responses        |
| Auth           | `src/auth.rs`: PBKDF2-SHA256 passwords, sessions, API keys           |
| Access control | `src/access.rs`: workspace/team/project roles and permission matrix   |
| Workspaces     | `src/handlers/workspaces.rs`: workspaces, teams, managers, invites    |
| Projects       | `src/handlers/projects.rs`: projects, columns, types, labels, roles,  |
|                | members, views, cycles, initiatives, webhooks                         |
| Issues         | `src/handlers/issues.rs`: issues, comments, activity, links, shares,  |
|                | attachments                                                           |
| Live updates   | `src/handlers/sync.rs` + revision triggers in the migration           |
| Background     | `src/handlers/background.rs`: Cron Trigger jobs (cleanup, auto-archive, |
|                | cycle rollover, agent schedules, import jobs, queued agent chats)      |
| Notifications  | `src/handlers/notify.rs`: inbox rows from comments, assignments,       |
|                | status changes and mentions, plus team Slack/Discord/Telegram delivery |
| MCP OAuth      | `src/handlers/oauth.rs`: dynamic client registration, authorize, token |
| Features       | `src/handlers/fields.rs`, `src/handlers/docs.rs`, `src/handlers/extras.rs`: fields, checklists, work logs, templates, boards, dashboards, documents, note boards, analytics, notifications, agents, imports |
| Platform       | `src/handlers/runtime.rs`: MCP JSON-RPC server, agent runner protocol (`/agent-chats/*`), integrations; `src/handlers/platform.rs`: signed webhook delivery, guarded link previews, SCIM 2.0 |
| Web UI         | `web/index.html`, `web/app.js`, `web/style.css` served by the Worker  |

### Auth

- Email/password sign-up and sign-in. Passwords use PBKDF2-HMAC-SHA256 with
  100,000 iterations and a per-user random salt.
- Session tokens are random 192-bit values stored hashed (SHA-256) in `session`.
  The cookie is `HttpOnly`, `SameSite=Lax`, and `Secure` on HTTPS.
- API keys (`sk_…`) are shown once, stored hashed, and accepted through
  `x-api-key` or `Authorization: Bearer`.
- Email verification and password reset use single-use hashed tokens in
  `email_token`. Links are sent through the email API when configured; set
  `AUTH_DEV_TOKENS=true` to return the token in the API response while no email
  API is configured.
- Google and generic OIDC sign-in use the authorization code flow: set
  `GOOGLE_CLIENT_ID` / `GOOGLE_CLIENT_SECRET`, or `OIDC_ISSUER`,
  `OIDC_CLIENT_ID`, `OIDC_CLIENT_SECRET` and `OIDC_LABEL`. The callback is
  `<origin>/api/auth/oauth/<provider>/callback`.
- Passkeys (WebAuthn, ES256) can be registered and used to sign in:
  `POST /api/auth/passkey/register/options|verify`, `POST /api/auth/passkey/login/options|verify`.
  Passkeys are listed and removed with `GET /account/passkeys` and
  `DELETE /account/passkeys/:id`.
- MCP clients can use OAuth 2.1 with PKCE: dynamic registration at
  `POST /oauth/register`, authorization at `GET /oauth/authorize`, and a
  bearer token (`oa_…`) from `POST /oauth/token`. Metadata is served under
  `/.well-known/oauth-authorization-server` and
  `/.well-known/oauth-protected-resource`.
- State-changing cookie-authenticated requests must come from a trusted origin
  (`ALLOWED_ORIGINS` or the Worker's own origin); otherwise the API answers 403
  with code `CSRF_ORIGIN_REJECTED`.

### Access model

- `workspace_manager` has `owner` and `admin`. An owner owns every project in the
  workspace; an admin has read-only access to every project.
- `team_member` has `owner`, `manager` and `member`. A team owner owns every
  project of the team; a team manager has read-only access. A plain team member
  reaches the projects they joined.
- `project_member` has `owner` and `member`, with an optional `role_id` pointing
  at `project_role.permissions` (JSON list like `["work_items:read", ...]`). A
  project owner bypasses the matrix. A project keeps at least one owner.
- Default roles create five columns (Backlog, Todo, In Progress, Done, Canceled)
  and three issue types (Task, Bug, Feature).

### Revision engine

SQLite triggers bump `revision` counters when issues, labels, comments or links
change. `GET /sync/rev?scopes=board:1,issue:42,inbox:1:<userId>` returns the
counters the caller may read (`work_items:read` in that project); inaccessible
scopes answer `"0"`. New notifications bump the recipient's `inbox` scope. The
web UI polls the project's board scope and refetches when it moves.

### Background jobs

A Cron Trigger (`* * * * *`) runs every minute and calls the job runner in
`src/handlers/background.rs`. The same runner can be invoked manually by the
instance owner with `POST /jobs/run`. Each run executes:

- expired session, API key, OAuth code/token and share link cleanup
- webhook retries: failed deliveries are stored with their payload and retried
  with backoff (1, 5, 15 and 60 minutes, up to 5 attempts)
- due snoozed notifications: the snooze is cleared, the inbox scope moves and
  the user is notified again by the configured channels
- auto-archive of stale issues using each project's
  `project_setting.auto_archive` thresholds (`completedDays` / `canceledDays`)
- cycle rollover: open issues of an ended cycle move to the next cycle, which
  is created when none exists
- due agent schedules: the cron expression is evaluated in UTC, the next run
  time is stored and a queued chat message is created
- pending import jobs for `plane`, `linear` and `trello` (plus inline JSON
  payloads with an `issues` array). Imported issues bring columns, labels,
  priority, archived flag, comments, attachments (stored in R2), custom fields
  and issue relations. Remote fetches follow API pagination cursors; issue
  processing is batched (`IMPORT_BATCH_SIZE`, default 100) and resumes from
  `import_job.processed`. Source tokens are encrypted in `import_job.config`
  when `IMPORT_ENCRYPTION_KEY` is set and are always redacted in responses
- queued agent chat messages: when `AI_API_KEY` is set, the worker calls an
  OpenAI-compatible `/chat/completions` endpoint (`AI_API_BASE`, default
  `https://api.openai.com/v1`; model from the agent or `AI_MODEL`) with the
  MCP tool definitions as function tools. It runs up to six tool steps, records
  `assistant`, `tool_call`, `tool_result`, `result` and `error` trace events in
  `agent_chat_event`, and stores the assistant reply

## API

Every planner route requires a session cookie or an API key. Errors are JSON:
`{ "error": "message" }`, with `code` on selected failures.

System and auth:

- `GET /health`, `GET /auth-config`, `GET /embed-sites`
- `POST /api/auth/sign-up/email`, `POST /api/auth/sign-in/email`,
  `POST /api/auth/sign-out`, `GET /api/auth/get-session`
- `POST /api/auth/send-verification-email`, `GET|POST /api/auth/verify-email`,
  `POST /api/auth/forgot-password`, `POST /api/auth/reset-password`
- `GET /api/auth/oauth/:provider`, `GET /api/auth/oauth/:provider/callback`
  (`provider` is `google` or `oidc`)
- `POST /api/auth/passkey/register/options|verify`,
  `POST /api/auth/passkey/login/options|verify`,
  `GET /account/passkeys`, `DELETE /account/passkeys/:id`
- `GET /me`
- `GET|POST /account/api-keys`, `DELETE /account/api-keys/:id`

Workspaces and teams:

- `GET|POST /workspaces`, `GET|PATCH /workspaces/:id`
- `POST /workspaces/:id/managers`, `DELETE /workspaces/:id/managers/:userId`
- `GET|POST /workspaces/:id/teams` (POST is the team creation route)
- `GET|POST /workspaces/:id/initiatives`, `PATCH|DELETE /initiatives/:id`
- `GET /teams`, `GET|PATCH|DELETE /teams/:id`
- `GET|POST /teams/:id/members`, `PATCH|DELETE /teams/:id/members/:userId`
- `GET|POST /teams/:id/projects`

Projects:

- `GET /projects`, `GET|PATCH|DELETE /projects/:projectKey`
- `GET|PUT /projects/:projectKey/settings`,
  `GET|PATCH /projects/:projectKey/settings/auto-archive`
- `POST /projects/:projectKey/archive`, `POST /projects/:projectKey/restore`
- `GET|POST /projects/:projectKey/columns`, `PATCH|DELETE /columns/:id`
- `GET|POST /projects/:projectKey/issue-types`, `PATCH|DELETE /issue-types/:id`
- `GET|POST /projects/:projectKey/labels`, `PATCH|DELETE /labels/:id`
- `GET|POST /projects/:projectKey/members`,
  `PATCH|DELETE /projects/:projectKey/members/:userId`
- `GET|POST /projects/:projectKey/roles`, `PATCH|DELETE /roles/:id`
- `GET|POST /projects/:projectKey/views`, `PATCH|DELETE /views/:id`
- `GET|POST /projects/:projectKey/cycles`, `PATCH|DELETE /cycles/:id`
- `GET|POST /projects/:projectKey/webhooks`, `DELETE /webhooks/:id`
- `POST /projects/:projectKey/invites`
- `GET /invites/:token`, `POST /invites/:token/accept`,
  `POST /invites/:token/reject`

Issues:

- `GET|POST /projects/:projectKey/issues`
- `GET /projects/:projectKey/issues/board`
- `GET /projects/:projectKey/issues/archived`
- `GET /projects/:projectKey/issues/search`
- `GET /projects/:projectKey/issues/:sequenceNumber`
- `GET /issues`, `GET /issues/search`
- `GET|PATCH|DELETE /issues/:id`
- `POST /issues/:id/archive`, `POST /issues/:id/restore`
- `GET|POST /issues/:id/comments`, `PATCH|DELETE /comments/:id`
- `GET /issues/:id/activity`
- `POST /issues/:id/links`, `DELETE /issues/:id/links/:linkId`
- `POST|DELETE /issues/:id/share`
- `GET /share/issue/:token` (public)
- `GET|POST /issues/:id/attachments`,
  `GET /attachments/:publicId/raw` (public), `DELETE /attachments/:id`
- `GET /sync/rev?scopes=...`

Custom fields, checklists and work logs:

- `GET|POST /projects/:projectKey/custom-fields`,
  `PATCH|DELETE /projects/:projectKey/custom-fields/:id`,
  `PUT /issues/:id/fields/:fieldId`
- `GET|POST /issues/:id/checklists`, `PUT /issues/:id/checklists/reorder`,
  `PATCH|DELETE /checklists/:id`,
  `POST /checklists/:id/items`, `POST /checklists/:id/items/batch`,
  `PUT /checklists/:id/items/reorder`,
  `PATCH|DELETE /checklists/items/:id`
- `GET|POST /issues/:id/worklogs`, `PATCH|DELETE /worklogs/:id`
- `POST /issues/:id/move`
- `PUT|DELETE /issues/:id/favorite`, `POST|DELETE /issues/:id/watch`,
  `PUT|DELETE /issues/:id/watchers/:userId`
- `POST /comments/:id/reactions`, `DELETE /comments/:id/reactions/:emoji`
- `GET|POST /projects/:projectKey/issue-templates`,
  `PATCH|DELETE /projects/:projectKey/issue-templates/:id`

Workspace extras:

- `GET /workspaces/:id/favorites`, `PUT /workspaces/:id/favorites/layout`,
  `POST /workspaces/:id/favorites/folders`,
  `PATCH|DELETE /favorites/folders/:id`
- `GET|POST /boards`, `PATCH|DELETE /boards/:id`,
  `PUT|DELETE /boards/:id/favorite`
- `GET|POST /workspaces/:id/project-templates`,
  `GET|PATCH|DELETE /workspaces/:id/project-templates/:id`,
  `GET /workspaces/:id/project-templates/:id/export`,
  `POST /workspaces/:id/project-templates/preview`,
  `POST /workspaces/:id/project-templates/import`
- `GET|POST /workspaces/:id/documents`, `GET|POST /teams/:id/documents`,
  `GET|POST /projects/:projectKey/documents`,
  `GET|PATCH|DELETE /documents/:id`, `POST /documents/:id/archive|restore|duplicate`,
  `GET|POST /documents/:id/comments`,
  `PATCH|DELETE /documents/:id/comments/:commentId`,
  `GET|POST /documents/:id/issues`, `DELETE /documents/:id/issues/:issueId`,
  `GET|POST /documents/:id/initiatives`,
  `DELETE /documents/:id/initiatives/:initiativeId`,
  `GET /documents/:id/revisions`, `GET /documents/:id/revisions/:revisionId`,
  `POST /documents/:id/revisions/:revisionId/restore`,
  `GET /documents/:id/export`
- `GET /projects/note-boards`, `GET|POST /projects/:projectKey/note-boards`,
  `GET|PATCH|DELETE /projects/:projectKey/note-boards/:id`
- `GET /projects/:projectKey/mention-candidates`

Project extras and account:

- `GET|POST /projects/:projectKey/dashboards`,
  `PUT /projects/:projectKey/dashboards/reorder`,
  `PATCH|DELETE /dashboards/:id`
- `GET|POST /projects/:projectKey/actions`,
  `GET /projects/:projectKey/actions/quick`,
  `PUT /projects/:projectKey/actions/reorder`,
  `PATCH|DELETE /actions/:id`
- `GET /projects/:projectKey/analytics/stats|breakdown|pulse|activity|throughput|burnup|agent-runs|agent-workload|agent-run-stats|webhook-stats`
- `GET|PUT /projects/:projectKey/settings`,
  `GET|PATCH /projects/:projectKey/settings/auto-archive`
- `POST /jobs/run` (instance owner; runs the same jobs as the Cron Trigger)
- `GET|POST /projects/:projectKey/import-jobs`,
  `GET /projects/:projectKey/import-jobs/export`,
  `GET /import-jobs/:id`, `POST /import-jobs/:id/pause|resume|cancel`
- `GET|POST /projects/:projectKey/repositories`,
  `DELETE /projects/:projectKey/repositories/:id`,
  `POST /projects/:projectKey/repositories/:id/sync`
- `GET /teams/:id/git-connections`,
  `GET /teams/:id/git-connections/oauth/start`,
  `DELETE /teams/:id/git-connections/:id`
- `GET /git/oauth/callback`, `POST /webhooks/github` (GitHub OAuth and
  `pull_request` webhook PR sync)
- `GET|POST /teams/:id/ai-agents`, `GET|PATCH|DELETE /teams/:id/ai-agents/:id`,
  `PUT /teams/:id/ai-agents/:id/projects`,
  `POST /teams/:id/ai-agents/:id/regenerate-key`,
  `GET /workspaces/:id/ai-agents`, `GET /ai-agents`,
  `GET /projects/:projectKey/ai-agents/options`,
  `GET|POST /projects/:projectKey/ai-agents/:id/chat`,
  `POST /projects/:projectKey/ai-agents/:id/run`
- `GET|POST /teams/:id/agent-skills`,
  `PATCH|DELETE /teams/:id/agent-skills/:id`
- `GET|POST /projects/:projectKey/agent-schedules`,
  `PATCH|DELETE /projects/:projectKey/agent-schedules/:id`
- `GET /notifications`, `GET /notifications/unread`,
  `POST /notifications/read-all`, `DELETE /notifications`,
  `POST /notifications/:id/read|snooze`, `DELETE /notifications/:id`
- `POST /mcp` (MCP JSON-RPC: `initialize`, `tools/list`, `tools/call` with
  `list_projects`, `list_issues`, `get_issue`, `create_issue`, `update_issue`,
  `add_comment`, `list_documents`, `mention_candidates`)
- `POST /agent-chats/claim`, `POST /agent-chats/invoke` (queue a chat message
  in a project assigned to the agent), `POST /agent-chats/:id/heartbeat|events|result`
  (agent API key auth through `x-agent-key` or `Authorization: Bearer`)
- `GET|POST /teams/:id/integrations`, `GET /teams/:id/integrations/catalog`,
  `GET /teams/:id/integrations/options`,
  `PATCH|DELETE /teams/:id/integrations/:id`
- `GET /projects/:projectKey/ai-agents/:agentId/chat/:messageId/events`,
  `POST /projects/:projectKey/ai-agents/:agentId/chat/:messageId/cancel`
- `GET|POST|PATCH|DELETE /scim/v2/{ServiceProviderConfig,Users,Groups}`
  (Bearer `SCIM_TOKEN`)
- Webhook delivery is signed with `X-Itsaplan-Signature: sha256=HMAC(secret, body)`
  and recorded in `webhook_delivery`.
- `GET|PATCH /account/preferences`
- `GET /me/home/counts`, `POST|DELETE /me/avatar`,
  `GET /avatars/:userId/raw`
- `GET /push/config`, `GET|POST|DELETE /push/subscriptions` (Web Push uses
  `VAPID_PRIVATE_KEY`, `VAPID_PUBLIC_KEY` and `VAPID_SUBJECT`)
- `GET /link-preview?url=...`
- `GET /.well-known/oauth-protected-resource`,
  `GET /.well-known/oauth-authorization-server`, `POST /oauth/register`,
  `GET /oauth/authorize`, `POST /oauth/token` (authorization code + PKCE; the
  issued bearer token works on `/mcp` and the API)

`projectKey` is either `KEY` (when unique among the caller's projects) or
`<team>.<KEY>`, where `<team>` is the team slug or the numeric team id.

## Verification

```sh
cd rust
cargo check --target wasm32-unknown-unknown
worker-build --release
```

## Differences from the TypeScript repository

This port covers the tracker core, supporting API resources, background jobs,
imports and the embedded single-page UI. The following parts of the TypeScript
repository are still not ported or are simplified:

- Next.js web app (replaced by the embedded single-page UI, which covers
  sign-in, projects, the board, the issue drawer, documents, note boards,
  analytics, notifications and project settings; workspace admin, team
  management, git connections, account security and god-mode screens use the
  API)
- AI agent trace events are stored in D1 and read by polling the events route;
  token-by-token live streaming over a socket is not implemented
- Document realtime collaboration, document assets and fine-grained document
  access controls
- Notification email is sent through a Resend-compatible API (`EMAIL_API_KEY`,
  `EMAIL_FROM`, `EMAIL_API_BASE`); Web Push is sent directly to browser push
  services with VAPID. Delivery respects the `emailNotifications` and
  `pushNotifications` preference flags.
- Import jobs map Plane, Linear and Trello states to columns with a fixed
  state-type mapping
- Chart rendering in the web UI (analytics endpoints return the data)
- Full MCP tool catalog (the server exposes the core project, issue, comment,
  document and mention tools)

The schema is SQLite/D1 rather than PostgreSQL/Drizzle. IDs use SQLite
`INTEGER PRIMARY KEY AUTOINCREMENT`; D1 is a single-writer database, and
sequence allocation uses `UPDATE project ... RETURNING`.
