# =============================================================================
# gshell (gVisor Agent Sandbox) + Safe Read-Only Web Fetch MCP Makefile
# =============================================================================
.DEFAULT_GOAL := help
SHELL         := /bin/bash
.SHELLFLAGS   := -euo pipefail -c

SCRIPTS        := scripts
INSTALL_DIR    ?= $(HOME)/.local/bin
CONFIG_DIR     ?= $(HOME)/.config/gshell
INSTALL_AGENTS ?= claude,codex,agy,opencode
UPDATE_PROFILE ?= penguintech
UPDATE_AGENTS  ?= claude,codex,agy
UPDATE_ARGS    ?=
ORCA_PLUGIN_ARGS ?=
HERMES_ARGS    ?=
SERVICE_UNIT   := penguintech-gshelld.service

.PHONY: help build install setup update firecrawl rootfs package orca orca-plugin hermes \
	service-start service-stop service-restart service-status lint test-no-stubs test-unit \
	test-scripts test-hermes test-orca test-orca-plugin test-safe-fetch-mcp test-mcp-http-bridge test-kube-proxy test-safe-docker-setup smoke-test live-test \
	live-test-safe-fetch safe-docker safe-docker-off live-test-safe-docker test-security \
	test pre-commit clean

help: ## Show all available make targets
	@grep -E '^[a-zA-Z0-9_-]+:.*?## .*$$' $(MAKEFILE_LIST) | \
	  awk 'BEGIN {FS = ":.*?## "}; {printf "  \033[36m%-22s\033[0m %s\n", $$1, $$2}' | sort

build: ## Build release workspace binaries (gshell, gshelld, gshell-guest)
	@cargo build --release --workspace

install: build ## Install release binaries, wrappers, g<agent> symlinks, and missing default configs
	@target_dir="$${CARGO_TARGET_DIR:-}"; \
	if [ -z "$$target_dir" ]; then \
		if meta_dir="$$(cargo metadata --format-version=1 --no-deps 2>/dev/null | python3 -c 'import json, sys; print(json.load(sys.stdin).get("target_directory", ""))' 2>/dev/null)" && [ -n "$$meta_dir" ]; then \
			target_dir="$$meta_dir"; \
		fi; \
	fi; \
	target_dir="$${target_dir:-target}"; \
	install -d "$(INSTALL_DIR)"; \
	for bin in gshell gshelld gshell-guest; do \
		tmp="$$(mktemp "$(INSTALL_DIR)/.$$bin.tmp.XXXXXX")"; \
		if ! install -m 0755 "$$target_dir/release/$$bin" "$$tmp" || ! mv -f "$$tmp" "$(INSTALL_DIR)/$$bin"; then \
			rm -f "$$tmp"; exit 1; \
		fi; \
	done; \
	for pair in \
		"0755:mcp/safe-fetch/safe_fetch.py:gshell-safe-fetch-mcp" \
		"0644:mcp/safe-fetch/safe_docker.py:gshell_safe_docker.py" \
		"0755:mcp/http-bridge/http_mcp_bridge.py:gshell-mcp-bridge" \
		"0755:kube/kube_proxy.py:gshell-kube-proxy"; do \
		mode="$${pair%%:*}"; rest="$${pair#*:}"; src="$${rest%%:*}"; dst="$${rest#*:}"; \
		tmp="$$(mktemp "$(INSTALL_DIR)/.$$dst.tmp.XXXXXX")"; \
		if ! install -m "$$mode" "$$src" "$$tmp" || ! mv -f "$$tmp" "$(INSTALL_DIR)/$$dst"; then \
			rm -f "$$tmp"; exit 1; \
		fi; \
	done; \
	bash -c 'set -euo pipefail; source "$(SCRIPTS)/setup-gshell.sh"; install_default_config "$(CURDIR)" "$(CONFIG_DIR)" "$(INSTALL_DIR)" 0 0 "$(INSTALL_AGENTS)" "$${GSHELL_PROFILE:-minimal}"'

setup: ## Install pinned gVisor (runsc/sentrydarwin), daemon service, SearXNG, wrappers, and rootfs
	@bash $(SCRIPTS)/setup-gshell.sh

update: ## Refresh binaries/configs/wrappers, check AppArmor, verify agents live, and wire Orca IDE
	@bash $(SCRIPTS)/update-gshell.sh --profile "$(UPDATE_PROFILE)" --agents "$(UPDATE_AGENTS)" --install-dir "$(INSTALL_DIR)" --config-dir "$(CONFIG_DIR)" $(UPDATE_ARGS)

firecrawl: ## Install the optional Firecrawl render stack (opt-in; never run by make setup)
	@bash $(SCRIPTS)/setup-gshell.sh --firecrawl-only $(FIRECRAWL_ARGS)

rootfs: ## Build declarative Ubuntu 24.04 agent rootfs from config/gshell/tools.yaml
	@bash $(SCRIPTS)/build-gshell-rootfs.sh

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
	bash $(SCRIPTS)/package-gshell.sh --os "$$os" --arch "$$arch" --bin-dir "$$target_dir/release" --out-dir dist

orca: ## Wire gshell wrappers into Orca IDE settings (pass ORCA_ARGS="--agents claude,codex,agy --force")
	@bash $(SCRIPTS)/setup-orca.sh $(ORCA_ARGS)

orca-plugin: ## Validate and install the Orca plugin (Orca must be running; ORCA_PLUGIN_ARGS="--dry-run" to preview)
	@bash $(SCRIPTS)/setup-orca-plugin.sh $(ORCA_PLUGIN_ARGS)

hermes: ## Install harness-hermes plugin, wrappers, shims, config, and MCP sync (HERMES_ARGS="--dry-run" to preview)
	@bash $(SCRIPTS)/setup-hermes.sh $(HERMES_ARGS)

service-start: ## Start the gshelld systemd user service (Linux only)
	@if [ "$$(uname -s)" != Linux ]; then echo "service-start: systemd --user services are Linux only" >&2; exit 1; fi
	@systemctl --user start $(SERVICE_UNIT)

service-stop: ## Stop the gshelld systemd user service; warns about running sandboxes first (Linux only)
	@if [ "$$(uname -s)" != Linux ]; then echo "service-stop: systemd --user services are Linux only" >&2; exit 1; fi
	@bash $(SCRIPTS)/warn-running-sandboxes.sh --gshell "$(INSTALL_DIR)/gshell" --mode stop
	@systemctl --user stop $(SERVICE_UNIT)

service-restart: ## Restart the gshelld systemd user service; warns about running sandboxes first (Linux only)
	@if [ "$$(uname -s)" != Linux ]; then echo "service-restart: systemd --user services are Linux only" >&2; exit 1; fi
	@bash $(SCRIPTS)/warn-running-sandboxes.sh --gshell "$(INSTALL_DIR)/gshell" --mode restart
	@systemctl --user restart $(SERVICE_UNIT)

service-status: ## Show the gshelld systemd user service status (Linux only)
	@if [ "$$(uname -s)" != Linux ]; then echo "service-status: systemd --user services are Linux only" >&2; exit 1; fi
	@systemctl --user status $(SERVICE_UNIT)

lint: ## Run rustfmt, shellcheck, and ruff checks
	@rustfmt --check crates/*/src/*.rs
	@shellcheck scripts/*.sh test/*.sh mcp/safe-fetch/*.sh
	@ruff check mcp/safe-fetch/safe_fetch.py mcp/safe-fetch/egress_proxy.py mcp/safe-fetch/safe_docker.py mcp/safe-fetch/tests/test_safe_fetch.py mcp/safe-fetch/tests/test_egress_proxy.py mcp/safe-fetch/tests/test_safe_docker.py mcp/http-bridge/http_mcp_bridge.py mcp/http-bridge/tests/test_http_mcp_bridge.py kube/kube_proxy.py kube/tests/test_kube_proxy.py test/live-safe-fetch-test.py

test-no-stubs: ## Verify zero stubs, placeholders, or forbidden println! in gshell-core/gshelld
	@bash $(SCRIPTS)/check-no-stubs.sh

test-unit: ## Run Rust unit tests across the workspace
	@cargo test --workspace

test-scripts: ## Run offline tests for setup-gshell.sh and keychain helpers
	@bash test/test-gshell-scripts.sh

test-hermes: ## Run offline tests for scripts/setup-hermes.sh and Hermes wrappers
	@bash test/test-hermes.sh

test-orca: ## Run offline tests for scripts/setup-orca.sh
	@bash test/test-orca.sh

test-orca-plugin: ## Run offline tests for the Orca plugin (Node 20+, no packages)
	@cd integrations/orca-plugin && node --test tests/*.test.mjs

test-safe-fetch-mcp: ## Run stdlib unittest suite for Safe Read-Only Web Fetch MCP
	@python3 -m unittest discover -s mcp/safe-fetch/tests -v

test-mcp-http-bridge: ## Run stdlib unittest suite for HTTP/OAuth2 MCP bridge
	@python3 -m unittest discover -s mcp/http-bridge/tests -v

test-kube-proxy: ## Run stdlib unittest suite for host-side Kubernetes API proxy
	@python3 -m unittest discover -s kube/tests -v

smoke-test: ## Run end-to-end smoke test against built release binaries and OTLP sink
	@bash test/smoke-test.sh

live-test: ## Run live host sandbox verification (pass LIVE_TEST_ARGS="--prefix /tmp/gshell-try --refresh")
	@bash test/live-sandbox-test.sh $(LIVE_TEST_ARGS)

live-test-safe-fetch: ## Test the installed safe-fetch MCP live: plain route, plus Firecrawl if opted in
	@python3 test/live-safe-fetch-test.py "$(INSTALL_DIR)/gshell-safe-fetch-mcp"

test-safe-docker-setup: ## Run offline tests for scripts/setup-safe-docker.sh (Linux, fake engines)
	@bash test/test-safe-docker-setup.sh

# Manual, opt-in only: never part of `make setup`. Make cannot take flags, so options are variables.
safe-docker: ## Enable safe docker for SAFE_DOCKER_ROOT=/abs/path [SAFE_DOCKER_ENGINE=docker|nerdctl] [SAFE_DOCKER_ARGS=--dry-run]
	@test -n "$(SAFE_DOCKER_ROOT)" || { echo "SAFE_DOCKER_ROOT=/absolute/project/path is required" >&2; exit 2; }
	@bash $(SCRIPTS)/setup-safe-docker.sh --root "$(SAFE_DOCKER_ROOT)" $(if $(SAFE_DOCKER_ENGINE),--engine $(SAFE_DOCKER_ENGINE)) $(SAFE_DOCKER_ARGS)

safe-docker-off: ## Disable safe docker (removes only ~/.config/gshell/safe-docker.json)
	@bash $(SCRIPTS)/setup-safe-docker.sh --disable

live-test-safe-docker: ## Build, run and attack a test container on the real engine (needs make safe-docker first)
	@python3 -I "$(INSTALL_DIR)/gshell_safe_docker.py" selftest --full --config "$(HOME)/.config/gshell/safe-docker.json"

test-security: ## Run gitleaks secret scan across repository sources
	@gitleaks detect --source . --no-git

test: test-unit test-scripts test-hermes test-orca test-orca-plugin test-safe-fetch-mcp test-mcp-http-bridge test-kube-proxy test-safe-docker-setup ## Run all unit and offline script tests

pre-commit: ## Run full pre-commit verification gate and record summary log
	@log_dir="/tmp/pre-commit-gshell-$$$$"; \
	mkdir -p "$$log_dir"; \
	log_file="$$log_dir/summary.log"; \
	: > "$$log_file"; \
	for step in lint test-no-stubs test-security build smoke-test test-unit test-scripts test-hermes test-orca test-orca-plugin test-safe-fetch-mcp test-mcp-http-bridge test-kube-proxy test-safe-docker-setup; do \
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
	printf 'Pre-commit passed all 14 gates; summary log: %s\n' "$$log_file"

clean: ## Clean Cargo build artifacts
	@cargo clean
