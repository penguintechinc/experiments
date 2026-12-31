# OpenShell Policy Updates

## Table of Contents

- [Changes Made](#changes-made)
  - [Added Claude AI Domains](#added-claude-ai-domains)
  - [Files Modified](#files-modified)
  - [Validation](#validation)
  - [Related Issue](#related-issue)

## Changes Made

### Added Claude AI Domains

Updated the `agent-policy.yaml` file to allow access to Claude AI domains:
- `claude.ai`
- `claude.com`

These domains were added to the `model_providers` network policy section to enable proper connectivity to Claude AI services.

### Files Modified

- `config/openshell/agent-policy.yaml`: Added two new endpoint entries for claude.ai and claude.com

### Validation

- YAML syntax validated using Python's yaml module
- Policy structure remains intact with all existing endpoints preserved
- Total model_providers endpoints: 14 (increased from 12)

### Related Issue

Fixes connection errors when attempting to access Claude AI services through OpenShell:
```
Unable to connect to Anthropic services
Failed to connect to api.anthropic.com: ECONNREFUSED
```

The policy now properly allows connections to both claude.ai and claude.com for authentication and API calls.
