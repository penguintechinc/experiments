# =============================================================================
# Standalone OpenShell Agent VMM + Safe Read-Only Fetch MCP Makefile
# =============================================================================
.DEFAULT_GOAL := help
SCRIPTS       := scripts

.PHONY: help openshell openshell-buildkit openshell-image orca test test-openshell test-orca test-safe-fetch-mcp

help: ## Show all available make targets
	@grep -E '^[a-zA-Z0-9_-]+:.*?## .*$$' $(MAKEFILE_LIST) | \
	  awk 'BEGIN {FS = ":.*?## "}; {printf "  \033[36m%-22s\033[0m %s\n", $$1, $$2}' | sort

openshell: ## Set up NVIDIA OpenShell (CLI, gateway, KVM/VM driver), SearXNG, wrappers, and safe-fetch MCP
	@$(SCRIPTS)/setup-openshell.sh

openshell-buildkit: ## Install pinned host rootless BuildKit v0.35.2 + mTLS PKI + openshell-buildkitd.service
	@$(SCRIPTS)/setup-buildkit-host.sh

openshell-image: ## Build custom Ubuntu 24.04 OpenShell agent VM rootfs (claude, codex, agy, dbus/keyring, linters)
	@$(SCRIPTS)/build-openshell-image.sh

orca: ## Optional: install Orca IDE (if missing) and wire OpenShell wrappers into Orca settings (run with Orca closed)
	@$(SCRIPTS)/setup-orca.sh

test: test-openshell test-orca test-safe-fetch-mcp ## Run all offline unit and fixture tests

test-openshell: ## Offline tests for scripts/setup-openshell.sh
	@test/test-openshell.sh

test-orca: ## Offline tests for scripts/setup-orca.sh
	@test/test-orca.sh

test-safe-fetch-mcp: ## Unit tests for the Safe Read-Only Web Fetch + SearXNG MCP server
	@python3 -m pytest -q mcp/safe-fetch/tests -p no:cacheprovider
