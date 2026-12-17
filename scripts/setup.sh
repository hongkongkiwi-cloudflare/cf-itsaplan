#!/usr/bin/env bash
set -euo pipefail
rustup target add wasm32-unknown-unknown
command -v worker-build >/dev/null || cargo install worker-build --locked
npx wrangler d1 create itsaplan || true
npx wrangler r2 bucket create itsaplan-attachments || true
npx wrangler d1 migrations apply itsaplan --local
echo "Put the D1 database_id into wrangler.toml, then run: make dev"
