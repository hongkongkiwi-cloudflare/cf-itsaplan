.PHONY: check fmt fmt-check lint test build dev deploy migrate-local migrate-remote clean

CARGO ?= cargo
WRANGLER ?= npx wrangler

check:
	$(CARGO) check --target wasm32-unknown-unknown

test:
	$(CARGO) test --lib

fmt:
	$(CARGO) fmt --all

fmt-check:
	$(CARGO) fmt --all -- --check

lint:
	$(CARGO) clippy --target wasm32-unknown-unknown --all-targets

build:
	worker-build --release

dev:
	$(WRANGLER) dev

deploy:
	$(WRANGLER) deploy

migrate-local:
	$(WRANGLER) d1 migrations apply itsaplan --local

migrate-remote:
	$(WRANGLER) d1 migrations apply itsaplan --remote

clean:
	$(CARGO) clean
	rm -rf build .wrangler
