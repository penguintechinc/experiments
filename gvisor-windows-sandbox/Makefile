SHELL := /usr/bin/env bash
.SHELLFLAGS := -euo pipefail -c

SYS_PATH := /usr/bin:/usr/local/bin:/bin:$(PATH)
INSTALL_DIR ?= $(HOME)/.local/bin

.PHONY: help build install lint test-no-stubs test-unit test-scripts smoke-test test pre-commit clean

help: ## Show available targets
	@grep -hE '^[a-zA-Z_-]+:.*?## ' $(MAKEFILE_LIST) \
		| awk 'BEGIN{FS=":.*?## "}{printf "  \033[36m%-18s\033[0m %s\n", $$1, $$2}'

build: ## Build release gwshell binary (host target)
	@PATH="$(SYS_PATH)" cargo build --release --workspace

install: build ## Atomically install Linux gwshell binary and WSL entrypoint
	@set -euo pipefail; \
	mkdir -p "$(INSTALL_DIR)"; \
	for pair in "target/release/gwshell:gwshell" "scripts/gwshell-wsl-entry.sh:gwshell-wsl-entry"; do \
		src="$${pair%%:*}"; dst="$(INSTALL_DIR)/$${pair#*:}"; \
		tmp="$$(mktemp "$(INSTALL_DIR)/.gwshell-install.XXXXXX")"; \
		install -m 0755 "$$src" "$$tmp"; \
		mv -f "$$tmp" "$$dst"; \
	done

lint: ## Run shellcheck and rustfmt check (when installed)
	@shellcheck scripts/*.sh test/*.sh
	@if PATH="$(SYS_PATH)" command -v rustfmt >/dev/null 2>&1; then \
		PATH="$(SYS_PATH)" cargo fmt --all --check; \
	else \
		echo "lint: rustfmt not installed in this environment (skipped)"; \
	fi

test-no-stubs: ## Enforce zero stubs and tracing usage in gwshell-core
	@bash scripts/check-no-stubs.sh

test-unit: ## Run Rust unit tests across gwshell-core and gwshell
	@PATH="$(SYS_PATH)" cargo test --workspace

test-scripts: ## Run offline tests for WSL entry, backend setup, Orca DB, and policy YAML
	@bash test/test-gwshell-scripts.sh

smoke-test: ## Run end-to-end smoke test with local OTLP telemetry sink
	@PATH="$(SYS_PATH)" bash test/smoke-test.sh

test: test-no-stubs test-unit test-scripts smoke-test ## Run all tests

pre-commit: lint test-no-stubs build test-unit test-scripts smoke-test ## Full pre-commit gate

clean: ## Remove Cargo target artifacts
	@rm -rf target
