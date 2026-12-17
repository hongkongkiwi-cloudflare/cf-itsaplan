# AGENTS.md

It's a Plan is a Cloudflare Workers-native project tracker written in Rust. It
uses D1, R2, an embedded single-page UI and Cron Triggers. There is no
JavaScript/TypeScript application code in this repository.

## Rules

- Keep it simple. Add an abstraction only when several concrete
  implementations need it.
- Study existing handlers and follow their patterns (`ApiResponse`, `ApiError`,
  `util::{first,all,run,insert}`).
- All database access goes through `src/util.rs`. `first/all/run/insert` use the
  current tenant route; `shared_*` always use the shared `DB` binding and are
  reserved for the tenant registry. `db(env)` and `batch` do not exist.
- Never use a tenant database for auth/session/registry data that must be
  shared across tenants; use `shared_*` there.
- New schema changes are a new numbered file in `migrations/`. Add the file to
  `MIGRATIONS` in `src/handlers/tenants.rs` so tenant databases get it too.
- Only Rust code. Web assets are plain HTML/CSS/JS served from `web/`.
- Use `cargo fmt` and keep `cargo check --target wasm32-unknown-unknown` clean.
- Do not commit secrets. Document new variables in `wrangler.toml` (commented)
  and `.env.example`.
- Worker code must not use Node or Bun APIs. External HTTP uses the `worker`
  fetch API.

## Commands

| Command | Purpose |
| --- | --- |
| `make check` | `cargo check --target wasm32-unknown-unknown` |
| `make fmt` | `cargo fmt --all` |
| `make lint` | `cargo clippy --target wasm32-unknown-unknown --all-targets` |
| `make build` | `worker-build --release` |
| `make migrate-local` | apply migrations to local D1 |
| `make dev` | `npx wrangler dev` |
| `make deploy` | `npx wrangler deploy` |

## Commits

`type(scope): summary`, for example `feat(tenants): add storage warnings`.
