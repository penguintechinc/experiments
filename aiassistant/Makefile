SHELL := /usr/bin/env bash
.SHELLFLAGS := -euo pipefail -c

CARGO ?= cargo
NPM ?= npm
HADOLINT ?= hadolint
SHELLCHECK ?= shellcheck
GITLEAKS ?= gitleaks
PYTHON ?= python3
COMPOSE_FILE := deploy/docker/docker-compose.yml
DB_ENV_FILE ?= $(HOME)/.config/agentic-assistant/db.env

CONTAINER_CLI := $(shell if [ -x /home/linuxbrew/.linuxbrew/bin/nerdctl ]; then echo /home/linuxbrew/.linuxbrew/bin/nerdctl; elif command -v nerdctl >/dev/null 2>&1; then command -v nerdctl; elif command -v docker >/dev/null 2>&1; then command -v docker; fi)

.PHONY: help setup db-up db-down migrate build webui-install webui-build \
        webui-test test lint test-security smoke-test pre-commit clean

help: ## Show available targets
	@grep -hE '^[a-zA-Z_-]+:.*?## ' $(MAKEFILE_LIST) \
		| awk 'BEGIN{FS=":.*?## "}{printf "  \033[36m%-18s\033[0m %s\n", $$1, $$2}'

setup: ## Verify Rust toolchain, linters, security scanners, and container runtime
	@set -euo pipefail; \
	missing=0; \
	for tool in $(CARGO) rustc protoc cargo-deny $(HADOLINT) $(SHELLCHECK) $(GITLEAKS) $(NPM) $(PYTHON); do \
		if ! command -v "$$tool" >/dev/null 2>&1; then \
			echo "ERROR: missing required tool: $$tool" >&2; \
			missing=$$((missing + 1)); \
		fi; \
	done; \
	if [ -z "$(CONTAINER_CLI)" ]; then \
		echo "ERROR: neither nerdctl nor docker found in PATH" >&2; \
		missing=$$((missing + 1)); \
	fi; \
	if [ "$$missing" -ne 0 ]; then \
		exit 1; \
	fi; \
	if git check-ignore -q Cargo.lock; then \
		echo "ERROR: Cargo.lock must not be ignored by .gitignore" >&2; \
		exit 1; \
	fi; \
	echo "setup ok: rustc=$$(rustc --version) container_cli=$(CONTAINER_CLI)"

db-up: ## Provision ~/.config/agentic-assistant/db.env (0600) and start pgvector
	./scripts/setup-db.sh

db-down: ## Stop pgvector and appliance containers cleanly
	@set -euo pipefail; \
	if [ -z "$(CONTAINER_CLI)" ]; then \
		echo "ERROR: neither nerdctl nor docker found" >&2; \
		exit 1; \
	fi; \
	if [ -f "$(DB_ENV_FILE)" ]; then \
		$(CONTAINER_CLI) compose -f "$(COMPOSE_FILE)" --env-file "$(DB_ENV_FILE)" --profile appliance down; \
	else \
		POSTGRES_PASSWORD=unused AA_MIGRATE_PASSWORD=unused AA_APP_PASSWORD=unused \
		DATABASE_URL=postgres://unused:unused@127.0.0.1:5433/agentic_assistant \
			$(CONTAINER_CLI) compose -f "$(COMPOSE_FILE)" --profile appliance down; \
	fi

migrate: ## Run database migrations explicitly as aa_migrate (override with MIGRATE_CMD=status|down)
	./scripts/migrate.sh $(or $(MIGRATE_CMD),up)

build: ## Build Rust workspace with locked Cargo.lock
	$(CARGO) build --workspace --locked

webui-install: ## Install WebUI npm dependencies from package-lock.json
	@set -euo pipefail; \
	if [ ! -f server/webui/package.json ]; then \
		echo "ERROR: server/webui/package.json not found" >&2; \
		exit 1; \
	fi
	cd server/webui && $(NPM) ci

webui-build: ## Build production WebUI static bundle
	@set -euo pipefail; \
	if [ ! -f server/webui/package.json ]; then \
		echo "ERROR: server/webui/package.json not found" >&2; \
		exit 1; \
	fi
	cd server/webui && $(NPM) run build

webui-test: ## Run WebUI unit tests
	@set -euo pipefail; \
	if [ ! -f server/webui/package.json ]; then \
		echo "ERROR: server/webui/package.json not found" >&2; \
		exit 1; \
	fi
	cd server/webui && $(NPM) test -- --run

test: ## Run Rust workspace tests and WebUI tests
	$(CARGO) test --workspace --locked
	$(MAKE) webui-test

lint: ## Run rustfmt, clippy, shell checks, hadolint, and deploy YAML/JSON checks
	$(CARGO) fmt --all --check
	$(CARGO) clippy --workspace --all-targets --locked -- -D warnings
	@set -euo pipefail; \
	sh_count=0; \
	for f in scripts/*.sh deploy/docker/initdb/*.sh deploy/vmm/*.sh; do \
		if [ -f "$$f" ]; then \
			bash -n "$$f"; \
			$(SHELLCHECK) "$$f"; \
			sh_count=$$((sh_count + 1)); \
		fi; \
	done; \
	if [ "$$sh_count" -eq 0 ]; then \
		echo "ERROR: zero shell scripts examined" >&2; \
		exit 1; \
	fi; \
	echo "lint: $$sh_count shell script(s) passed bash -n and shellcheck"
	$(HADOLINT) deploy/docker/Dockerfile.server
	@set -euo pipefail; \
	$(PYTHON) -c 'import yaml, json, sys; yaml.safe_load(open(sys.argv[1])); yaml.safe_load(open(sys.argv[2])); yaml.safe_load(open(sys.argv[3])); json.load(open(sys.argv[4]))' \
		deploy/docker/docker-compose.yml \
		deploy/vmm/cloud-init/user-data.yaml.tmpl \
		deploy/vmm/cloud-init/network-config.yaml.tmpl \
		deploy/vmm/biome.json
	@echo "lint: YAML and JSON manifests validated (4 files)"

test-security: ## Run cargo-deny policy checks and gitleaks secret scan
	$(CARGO) deny check
	$(GITLEAKS) detect --source . --no-git --redact

smoke-test: build ## Verify built binaries, Compose config, and VMM host/template checks
	@set -euo pipefail; \
	if [ -z "$(CONTAINER_CLI)" ]; then \
		echo "ERROR: neither nerdctl nor docker found" >&2; \
		exit 1; \
	fi; \
	target_dir="$$($(CARGO) metadata --format-version 1 --no-deps | $(PYTHON) -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"; \
	checked=0; \
	for bin in aa aa-server; do \
		bin_path="$$target_dir/debug/$$bin"; \
		if [ ! -x "$$bin_path" ]; then \
			echo "smoke-test: FAIL missing binary $$bin_path" >&2; \
			exit 1; \
		fi; \
		"$$bin_path" --version >/dev/null; \
		echo "smoke-test: $$bin --version ok"; \
		checked=$$((checked + 1)); \
	done; \
	echo "smoke-test: $$checked binaries verified"; \
	POSTGRES_PASSWORD=smoke AA_MIGRATE_PASSWORD=smoke AA_APP_PASSWORD=smoke \
	DATABASE_URL=postgres://aa_app:smoke@127.0.0.1:5433/agentic_assistant \
		$(CONTAINER_CLI) compose -f "$(COMPOSE_FILE)" config >/dev/null; \
	echo "smoke-test: compose config ok"; \
	if [ -r /dev/kvm ] && [ -w /dev/kvm ]; then \
		./deploy/vmm/launch-qemu-kvm.sh --check-host; \
	else \
		echo "smoke-test: /dev/kvm unavailable; skipping KVM device check" >&2; \
	fi
	if [ -x ./scripts/smoke-test.sh ]; then \
		./scripts/smoke-test.sh; \
	fi

pre-commit: ## Run full pre-commit validation suite in fail-fast order
	$(MAKE) lint
	$(MAKE) test-security
	$(MAKE) build
	$(MAKE) smoke-test
	$(MAKE) test

clean: ## Remove Rust, WebUI, and VMM transient build artifacts
	$(CARGO) clean
	rm -rf server/webui/dist deploy/vmm/.work
