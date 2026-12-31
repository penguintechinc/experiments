# gVisor Probe (throwaway)

Read-only Orca plugin that reports facts we cannot test from inside the gVisor sandbox.
It stops, starts, launches, closes and types into nothing, and writes no files.

## Table of Contents

- [Load](#load)
- [Run](#run)
- [Unload](#unload)

## Load
    orca-ide plugin dev load /home/penguin/orca/workspaces/experiments/gvisor-sandbox/gshell/integrations/orca-plugin-probe
Orca prints an approval command (`--approve <fingerprint>`). Run it yourself.

## Run
1. Start a terminal agent in Orca (e.g. Claude Code) and let it finish one turn, so an `agent.status.changed` event is seen.
2. Open the command palette and run "gVisor Probe: Report". The report is returned and also written to `orca plugin logs local.gvisor-probe`.
3. Paste the report back. Workspace IDs may contain local paths: review it before sharing.

## Unload
    orca-ide plugin dev unload /home/penguin/orca/workspaces/experiments/gvisor-sandbox/gshell/integrations/orca-plugin-probe
(Subcommand per `orca plugin dev --help`: `unload <dir|plugin-key>`; key is `local.gvisor-probe`.)

Delete this folder when done.
