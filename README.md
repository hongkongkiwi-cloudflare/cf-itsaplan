# It's a Plan — Cloudflare Workers (Rust)

A self-hosted project tracker that runs entirely on Cloudflare Workers. One
Rust Worker serves the HTTP API, the embedded single-page web UI and the cron
jobs. Storage uses Cloudflare D1 (SQLite) and R2 for attachments.

## Stack

- Rust (`worker` crate) compiled to `wasm32-unknown-unknown`
- D1 for relational data, with migrations in `migrations/`
- R2 for issue attachments and avatars
- Embedded single-page UI in `web/`, served by the Worker
- Cron Trigger every minute for background jobs

## Quick start

```sh
./scripts/setup.sh            # add wasm target, worker-build, create D1/R2
# put the printed database_id into wrangler.toml
make migrate-local            # apply migrations to the local D1
make dev                      # npx wrangler dev -> http://localhost:8787
```

The first account created becomes the instance owner (`user.role = 'god'`).
Sign-up creates a personal workspace, a team and a session cookie. Create a
project in the sidebar, then add and move issues on the board.

## Deploy

```sh
npx wrangler d1 create itsaplan          # put database_id into wrangler.toml
npx wrangler r2 bucket create itsaplan-attachments
npx wrangler d1 migrations apply itsaplan --remote
npx wrangler deploy
```

Set secrets with `npx wrangler secret put <NAME>`:

- `SCIM_TOKEN` enables SCIM 2.0 provisioning under `/scim/v2`
- `IMPORT_ENCRYPTION_KEY` encrypts stored import credentials (AES-128-GCM)
- `AI_API_KEY` (plus optional `AI_API_BASE`, `AI_MODEL`) lets queued agent chats
  call an OpenAI-compatible chat completions endpoint
- `EMAIL_API_KEY` (plus `EMAIL_FROM`, `EMAIL_API_BASE`) sends verification,
  reset and notification email through a Resend-compatible API
- `VAPID_PRIVATE_KEY`, `VAPID_PUBLIC_KEY` and `VAPID_SUBJECT` enable Web Push
- `GOOGLE_CLIENT_SECRET`, `OIDC_CLIENT_SECRET`, `GITHUB_CLIENT_SECRET`,
  `GITHUB_WEBHOOK_SECRET`, `GITLAB_CLIENT_SECRET`, `GITLAB_WEBHOOK_SECRET`
  enable the matching sign-in and git integrations
- `CF_API_TOKEN` and `CF_ACCOUNT_ID` let the Worker provision and query remote
  tenant D1 databases

Plain variables live in `wrangler.toml`; see `.env.example` for the full list.
Set `ALLOWED_ORIGINS` to the web origins that may send cookie-authenticated
requests. `APP_URL` is used in verification and reset links.

## Multi-tenant D1

A single installation can serve multiple tenants, each with its own D1 database
(the D1 size limit is 10 GiB per database). Tenants live in the shared `DB`
binding in the `tenant` table. A request selects a tenant with the
`x-tenant-id` header, a registered host name (`tenant_host`), or the first host
label when `TENANT_SUBDOMAIN=true`. Requests without a tenant use the shared
database (`default` tenant).

Tenant database modes:

- `shared`: uses the default `DB` binding (single-tenant or default tenant)
- `binding`: uses a named D1 binding added to `wrangler.toml`
- `remote`: uses a D1 database through the Cloudflare API; can be provisioned
  automatically from the Worker when `CF_API_TOKEN` and `CF_ACCOUNT_ID` exist

Manage tenants as the instance owner:

- `GET /admin/tenants`, `POST /admin/tenants` — list and create tenants
  (`mode`, `bindingName`, `databaseId`, `host`, `autoCreate`)
- `GET|PATCH|DELETE /admin/tenants/:id` — inspect, update or remove a tenant
- `POST /admin/tenants/:id/provision` — create a remote D1 database, run all
  migrations and switch the tenant to it
- `POST /admin/tenants/:id/migrate` — move a tenant to a dedicated database
  (`mode: "binding" | "remote"`, optional `bindingName` / `databaseId`,
  `copyData` default true). The target is migrated and receives a copy of the
  shared database tables. Use this while the shared database holds one tenant's
  data, or export/import manually otherwise.
- `GET /admin/tenants/:id/usage` — storage used, limit and status

Storage checks run on every cron tick. Status becomes `warning` at 80%,
`critical` at 95% and `full` at 100%; responses carry
`x-itsaplan-storage-warning` when not `ok`, and write requests answer 507 with
code `TENANT_STORAGE_FULL` when the database is full. `D1_MAX_BYTES` overrides
the default limit (10 GiB), `SHARED_DATABASE_ID` enables size checks for the
shared database, and `D1_MAX_BYTES` / `SHARED_DATABASE_ID` are read from vars.

See [docs/multi-tenant.md](docs/multi-tenant.md) for details.

## Architecture

| Concern | Implementation |
| --- | --- |
| HTTP entry | `src/lib.rs`: `#[event(fetch)]`, CSRF origin check, CORS, tenant routing, dispatch |
| Data | `src/util.rs`: tenant-aware D1 helpers (binding and remote API), shared registry helpers, `Val` binds |
| Tenants | `src/handlers/tenants.rs`: registry, routing, provisioning, migration, storage checks |
| Auth | `src/auth.rs`: PBKDF2-SHA256 passwords, sessions, API keys |
| Access control | `src/access.rs`: workspace/team/project roles and permission matrix |
| Workspaces | `src/handlers/workspaces.rs`: workspaces, teams, managers, invites |
| Projects | `src/handlers/projects.rs`: projects, columns, types, labels, roles, members, views, cycles, initiatives, webhooks |
| Issues | `src/handlers/issues.rs`: issues, comments, activity, links, shares, attachments |
| Live updates | `src/handlers/sync.rs` + revision triggers in the migrations |
| Background | `src/handlers/background.rs`: cron jobs per tenant |
| Notifications | `src/handlers/notify.rs`, `push.rs`: inbox, email, Web Push, Slack/Discord/Telegram |
| MCP OAuth | `src/handlers/oauth.rs`: dynamic client registration, authorize, token |
| Features | `fields.rs`, `docs.rs`, `extras.rs`: fields, checklists, work logs, templates, boards, dashboards, documents, note boards, analytics, notifications, agents, imports |
| Platform | `runtime.rs`: MCP JSON-RPC server and agent runner protocol; `platform.rs`: signed webhook delivery, link previews, SCIM 2.0; `passkey.rs`: WebAuthn; `git.rs`: GitHub and GitLab OAuth, PR/MR webhook and sync |
| Web UI | `web/index.html`, `web/app.js`, `web/style.css` served by the Worker |

### Auth

- Email/password sign-up and sign-in. Passwords use PBKDF2-HMAC-SHA256 with
  100,000 iterations and a per-user random salt. Session tokens are random
  192-bit values stored hashed in `session`; the cookie is `HttpOnly`,
  `SameSite=Lax` and `Secure` on HTTPS.
- API keys (`sk_…`) are shown once, stored hashed, and accepted via `x-api-key`
  or `Authorization: Bearer`.
- Email verification and reset use single-use hashed tokens in `email_token`.
  `AUTH_DEV_TOKENS=true` returns tokens while no email API is configured.
- Magic-link sign-in: `POST /api/auth/magic-link` sends a single-use link (15
  minutes, hashed in `magic_link`); `GET|POST /api/auth/magic-link/verify`
  signs in and creates the account when it does not exist yet. With
  `AUTH_DEV_TOKENS=true` and no email provider the response carries
  `magicLinkToken`.
- Google and generic OIDC sign-in use the authorization code flow; the callback
  is `<origin>/api/auth/oauth/<provider>/callback`.
- WebAuthn passkeys (`ES256`) register via `POST /api/auth/passkey/register/*`
  and sign in via `POST /api/auth/passkey/login/*`; `GET /account/passkeys`
  lists them and `DELETE /account/passkeys/:id` removes one.
- MCP clients use OAuth 2.1 with PKCE (`/oauth/register`, `/oauth/authorize`,
  `/oauth/token`, metadata under `/.well-known/`).
- Cookie-authenticated writes require a trusted `Origin`
  (`ALLOWED_ORIGINS` or the Worker's own origin), else 403
  `CSRF_ORIGIN_REJECTED`.

### Access model

- `workspace_manager`: `owner` reaches every project; `admin` has read-only
  access to every project in the workspace.
- `team_member`: `owner` owns every project of the team; `manager` is
  read-only; `member` reaches joined projects.
- `project_member`: `owner` bypasses the permission matrix; `member` may carry a
  `role_id` pointing at `project_role.permissions` (JSON list such as
  `["work_items:read"]`).
- Default projects have five columns (Backlog, Todo, In Progress, Done,
  Canceled) and three issue types (Task, Bug, Feature).

### Revision engine

SQLite triggers bump `revision` counters when issues, labels, comments or links
change. `GET /sync/rev?scopes=board:1,issue:42,inbox:1:<userId>` returns
counters for readable scopes; inaccessible scopes answer `"0"`. New
notifications bump the recipient's `inbox` scope. The web UI polls the board
scope and refetches when it moves.

### Background jobs

A cron trigger runs every minute for every tenant route. `POST /jobs/run` runs
the same jobs on demand for the instance owner. Each run does:

- expired session, API key, OAuth code/token and share link cleanup
- signed webhook delivery retries with backoff (1, 5, 15, 60 minutes, 5 max)
- due snoozed notification delivery
- auto-archive using `project_setting.auto_archive` thresholds
- cycle rollover: open issues of an ended cycle move to the next cycle
- due agent schedules, pending import jobs, queued agent chat messages
- tenant storage refresh (`warning` / `critical` / `full`)

### Main endpoints

- Auth: `/api/auth/*` (sign-up, sign-in, session, verification, password reset,
  Google/OIDC, passkey)
- Workspaces, teams, invites, SCIM 2.0 (`/scim/v2/*`)
- Projects, columns, labels, issue types, roles, views, cycles, initiatives,
  webhooks, repositories, git connections
- Issues, comments, activity, links, shares, attachments
- Documents (revisions, collaboration sessions/steps, assets, access, lock),
  note boards, checklists, work logs, custom fields, templates, boards,
  dashboards, analytics, favorites, notifications
- Sync, link previews, push subscriptions, avatars, account preferences
- Connected OAuth applications (`/account/connected-apps`), notification
  preferences (`/account/notification-preferences`,
  `/projects/:projectKey/notification-preferences`) and team notification
  settings (`/teams/:id/notification-settings`)
- Agent runs: `/agent-chats/claim`, `/agent-chats/invoke`,
  `/agent-chats/:id/heartbeat|events|result`
- Agent chat streaming: `GET /projects/:projectKey/ai-agents/:id/chat/:messageId/stream`
  (SSE) and `POST .../cancel`; model tokens and tool trace events stream while the
  background job runs
- Team integrations: `/teams/:id/integrations*` (Slack, Discord, Mattermost,
  Telegram and generic webhooks; `POST .../test` sends a test message)
- Project webhooks: `/projects/:projectKey/webhooks*` (`PATCH /webhooks/:id`
  edits or pauses one, `POST /webhooks/:id/test` sends a test event,
  `GET /projects/:projectKey/webhooks/:id/deliveries` lists delivery history)
- MCP: `POST /mcp` (JSON-RPC, 39 tools)
- Admin: `/admin/tenants*`, `/admin/email-templates*`
- Public pages: `/s/:token` (shared issue) and `/invite/:token` (invite landing)
- Instance owner: `/god/users`, `/god/users/:id` (role, deactivation,
  deletion, email verification), `/god/stats`, `/god/roles`
- API docs: `GET /openapi.json` (OpenAPI 3.1) and `GET /api/docs` (HTML)

`projectKey` is `KEY` when unique among the caller's projects, or
`<team>.<KEY>` where `<team>` is the team slug or numeric team id.

## Tooling

```sh
make check         # cargo check --target wasm32-unknown-unknown
make test          # cargo test --lib (unit tests)
make fmt           # cargo fmt --all
make lint          # cargo clippy --target wasm32-unknown-unknown --all-targets
make build         # worker-build --release
make migrate-local # apply migrations to local D1
make dev           # npx wrangler dev
make deploy        # npx wrangler deploy
```

`.cargo/config.toml` adds `cargo check-wasm`, `cargo lint` and
`cargo build-worker` aliases. CI runs fmt, clippy, check, `worker-build` and
local migrations (`.github/workflows/ci.yml`); deploy workflow uses repository
secrets `CLOUDFLARE_API_TOKEN` and `CLOUDFLARE_ACCOUNT_ID`.

## Limitations

- Import jobs map Plane, Linear and Trello states to columns with a fixed
  state-type mapping.
- Git integrations cover GitHub and GitLab; other providers need their own
  client.
- The embedded UI covers sign-in (password, magic link, OIDC/Google, passkey,
  password reset), projects, board with issue sharing links, cycles,
  initiatives, dashboards with a widget editor, documents (collaboration,
  assets, access, lock), note boards, agent schedules, project members, MCP
  info, analytics, inbox, AI chat with streamed trace, workspaces, teams
  (including notification settings), git connections, account security (API
  keys, passkeys, push, notification preferences, connected applications),
  owner tenants, owner users and email template administration. It includes
  public share pages (`/s/:token`), invite landing pages (`/invite/:token`),
  per-section project settings (general, states, labels, issue types, custom
  fields, issue templates, integrations, webhooks, auto-archive, members and
  invites, git repositories, import/export) and light/dark themes.
- Slack, Discord and Mattermost integrations use incoming webhook URLs; OAuth
  app installation flows are not included.
- The old `apps/bot` and `apps/worker` processes have no separate port: cron
  triggers in this Worker run the background jobs, and agent runners talk to
  `/agent-chats/*` and `/projects/:projectKey/ai-agents/*`. The old packages are
  merged into the single crate (`auth`, `crypto`, `db`, `net`, `storage` as
  modules).
- Shared-database tenants see the same data. Give every additional tenant its
  own database (`binding` or `remote`).

The schema is SQLite/D1. IDs use `INTEGER PRIMARY KEY AUTOINCREMENT`; sequence
allocation uses `UPDATE project ... RETURNING`.
