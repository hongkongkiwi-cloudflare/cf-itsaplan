# Multi-tenant databases

Tenant registry rows are stored in the shared `DB` binding. The registry is
shared by every tenant; application data is stored in the database selected by
the tenant route.

## Request routing

1. `x-tenant-id` header (name configurable with `TENANT_HEADER`).
2. Exact host match in `tenant_host` (set with `host` when creating or updating
   a tenant).
3. First label of a three-part host when `TENANT_SUBDOMAIN=true`.
4. Otherwise the `default` tenant, which uses the shared `DB` binding.

An unknown explicit tenant id returns 404. Responses include
`x-itsaplan-tenant: <id>`. Scheduled jobs run once for every tenant route and
the default route, so each tenant database runs its own cleanup, schedules,
webhooks and imports.

## Modes

- `shared`: shared `DB` binding. This is the default tenant and suitable for a
  single-tenant installation.
- `binding`: named D1 binding (`bindingName`) added to `wrangler.toml`:
  `[[d1_databases]] binding = "TENANT_ACME" database_name = "itsaplan-acme"
  database_id = "<uuid>"`. The operator applies migrations with
  `npx wrangler d1 migrations apply itsaplan-acme --remote`.
- `remote`: a D1 database reached through the Cloudflare API using
  `CF_ACCOUNT_ID` and `CF_API_TOKEN` (Worker secret). The operator can pass the
  database id or let the Worker create the database and apply all migrations.

The `remote` back end sends each query to
`POST /accounts/{account_id}/d1/database/{database_id}/query` with JSON
parameters. Every query costs one API call, so remote mode trades latency and
API quota for unlimited database count and automatic provisioning. `binding`
mode stays in the Worker runtime without extra HTTP calls.

## API examples

Create a tenant on a new remote database:

```sh
curl -X POST "$ORIGIN/admin/tenants" \
  -H "Authorization: Bearer $TOKEN" -H "content-type: application/json" \
  -d '{"id":"acme","name":"Acme","autoCreate":true,"host":"acme.example.com"}'
```

Create a tenant using an existing database id, or a named binding:

```json
{ "id": "beta", "name": "Beta", "mode": "remote", "databaseId": "<uuid>" }
{ "id": "gamma", "name": "Gamma", "mode": "binding", "bindingName": "TENANT_GAMMA" }
```

Move a tenant to its own database later:

```sh
curl -X POST "$ORIGIN/admin/tenants/default/migrate" \
  -H "Authorization: Bearer $TOKEN" -H "content-type: application/json" \
  -d '{"mode":"remote","copyData":true}'
```

With no `databaseId`, a remote database is created first. The Worker applies
migrations, copies every application table from the shared database with
`INSERT OR REPLACE`, and updates the registry. Only tables `tenant`,
`tenant_host` and `d1_migrations` are skipped. Attachments remain in the shared
R2 bucket because R2 objects are keyed by id. Copy the data while the shared
database contains a single tenant's data.

## Storage and limits

D1 limits each database to a configurable size (default 10 GiB, or
`D1_MAX_BYTES`). On every cron run the Worker refreshes each tenant's database
size through the Cloudflare API when `CF_API_TOKEN`, `CF_ACCOUNT_ID` and a
database id are available (`SHARED_DATABASE_ID` covers the shared database):

| Status | Threshold | Effect |
| --- | --- | --- |
| `ok` | < 80% | normal |
| `warning` | >= 80% | `x-itsaplan-storage-warning: warning` |
| `critical` | >= 95% | `x-itsaplan-storage-warning: critical` |
| `full` | >= 100% | write requests return 507 `TENANT_STORAGE_FULL`; reads still work |

`GET /admin/tenants/:id/usage` returns used bytes, limit, percentage and
status. Move the tenant to a larger dedicated database, or raise
`D1_MAX_BYTES` when the provider limit grows, to clear the condition.
