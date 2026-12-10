.PHONY: build test lint fmt check clean pre-commit

build:
	cargo build

test:
	cargo test

lint:
	cargo clippy --all-targets -- -D warnings

fmt:
	cargo fmt -- --check

check: fmt lint test

clean:
	cargo clean

pre-commit: check
