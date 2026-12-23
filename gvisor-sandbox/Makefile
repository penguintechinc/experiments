# =============================================================================
# gVisor Agent Sandbox (gshell) + Safe Read-Only Web Fetch MCP Makefile
# =============================================================================
.DEFAULT_GOAL := help
SHELL         := /bin/bash
.SHELLFLAGS   := -euo pipefail -c

SCRIPTS       := scripts
INSTALL_DIR   ?= $(HOME)/.local/bin

.PHONY: help build install setup rootfs package orca lint test-no-stubs test-unit \
	test-scripts test-orca test-safe-fetch-mcp smoke-test live-test test-security \
	test pre-commit clean

help: ## Show all available make targets
	@grep -E '^[a-zA-Z0-9_-]+:.*?## .*$$' $(MAKEFILE_LIST) | \
	  awk 'BEGIN {FS = ":.*?## "}; {printf "  \033[36m%-22s\033[0m %s\n", $$1, $$2}' | sort

build: ## Build release workspace binaries (gshell, gshelld, gshell-guest)
	@cargo build --release --workspace

install: build ## Install release binaries and safe-fetch MCP to $(INSTALL_DIR)
	@target_dir="$${CARGO_TARGET_DIR:-}"; \
	if [ -z "$$target_dir" ]; then \
		if meta_dir="$$(cargo metadata --format-version=1 --no-deps 2>/dev/null | python3 -c 'import json, sys; print(json.load(sys.stdin).get("target_directory", ""))' 2>/dev/null)" && [ -n "$$meta_dir" ]; then \
			target_dir="$$meta_dir"; \
		fi; \
	fi; \
	target_dir="$${target_dir:-target}"; \
	install -d "$(INSTALL_DIR)"; \
	install -m 0755 "$$target_dir/release/gshell" "$$target_dir/release/gshelld" "$$target_dir/release/gshell-guest" "$(INSTALL_DIR)/"; \
	install -m 0755 mcp/safe-fetch/safe_fetch.py "$(INSTALL_DIR)/gshell-safe-fetch-mcp"

setup: ## Install pinned gVisor (runsc/sentrydarwin), daemon service, SearXNG, wrappers, and rootfs
	@$(SCRIPTS)/setup-gshell.sh

rootfs: ## Build declarative Ubuntu 24.04 agent rootfs from config/gshell/tools.yaml
	@$(SCRIPTS)/build-gshell-rootfs.sh

package: build ## Build local distributable packages (.tar.gz/.deb/.rpm or .tar.gz/.pkg) into dist/
	@target_dir="$${CARGO_TARGET_DIR:-}"; \
	if [ -z "$$target_dir" ]; then \
		if meta_dir="$$(cargo metadata --format-version=1 --no-deps 2>/dev/null | python3 -c 'import json, sys; print(json.load(sys.stdin).get("target_directory", ""))' 2>/dev/null)" && [ -n "$$meta_dir" ]; then \
			target_dir="$$meta_dir"; \
		fi; \
	fi; \
	target_dir="$${target_dir:-target}"; \
	os="$$(uname -s | tr '[:upper:]' '[:lower:]')"; \
	arch="$$(uname -m)"; \
	case "$$arch" in x86_64|amd64) arch=amd64 ;; aarch64|arm64) arch=arm64 ;; esac; \
	$(SCRIPTS)/package-gshell.sh --os "$$os" --arch "$$arch" --bin-dir "$$target_dir/release" --out-dir dist

orca: ## Wire gshell wrappers into Orca IDE settings (run with Orca closed)
	@$(SCRIPTS)/setup-orca.sh

lint: ## Run rustfmt, shellcheck, and ruff checks
	@rustfmt --check crates/*/src/*.rs
	@shellcheck scripts/*.sh test/*.sh mcp/safe-fetch/*.sh
	@ruff check mcp/safe-fetch/safe_fetch.py mcp/safe-fetch/tests/test_safe_fetch.py

test-no-stubs: ## Verify zero stubs, placeholders, or forbidden println! in gshell-core/gshelld
	@$(SCRIPTS)/check-no-stubs.sh

test-unit: ## Run Rust unit tests across the workspace
	@cargo test --workspace

test-scripts: ## Run offline tests for setup-gshell.sh and keychain helpers
	@test/test-gshell-scripts.sh

test-orca: ## Run offline tests for scripts/setup-orca.sh
	@test/test-orca.sh

test-safe-fetch-mcp: ## Run stdlib unittest suite for Safe Read-Only Web Fetch MCP
	@python3 -m unittest discover -s mcp/safe-fetch/tests -v

smoke-test: ## Run end-to-end smoke test against built release binaries and OTLP sink
	@test/smoke-test.sh

live-test: ## Run live host sandbox verification (pass LIVE_TEST_ARGS="--prefix /tmp/gshell-try --refresh")
	@test/live-sandbox-test.sh $(LIVE_TEST_ARGS)

test-security: ## Run gitleaks secret scan across repository sources
	@gitleaks detect --source . --no-git

test: test-unit test-scripts test-orca test-safe-fetch-mcp ## Run all unit and offline script tests

pre-commit: ## Run full pre-commit verification gate and record summary log
	@log_dir="/tmp/pre-commit-gvisor-sandbox-$$$$"; \
	mkdir -p "$$log_dir"; \
	log_file="$$log_dir/summary.log"; \
	: > "$$log_file"; \
	for step in lint test-no-stubs test-security build smoke-test test-unit test-scripts test-orca test-safe-fetch-mcp; do \
		printf '[%s] START %s\n' "$$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$$step" | tee -a "$$log_file"; \
		if $(MAKE) --no-print-directory "$$step"; then \
			printf '[%s] PASS  %s\n' "$$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$$step" | tee -a "$$log_file"; \
		else \
			rc=$$?; \
			printf '[%s] FAIL  %s (exit %d)\n' "$$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$$step" "$$rc" | tee -a "$$log_file" >&2; \
			printf 'Pre-commit failed at step %s; summary log: %s\n' "$$step" "$$log_file" >&2; \
			exit "$$rc"; \
		fi; \
	done; \
	printf 'Pre-commit passed all 9 gates; summary log: %s\n' "$$log_file"

clean: ## Clean Cargo build artifacts
	@cargo clean
