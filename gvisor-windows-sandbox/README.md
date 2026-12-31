# gvisor-windows-sandbox (`gwshell`)

Cross-platform gVisor launcher that runs **Windows 11 native apps** (`.cmd`, `.exe` on `amd64`/`arm64`) and **WSL2/WSL3 Linux apps** inside `runsc` + `gshelld` ([`gshell/`](../gshell/README.md)), with out-of-band Credential Manager secret staging and Orca IDE integration.

> [!NOTE]
> Arbitrary Windows PE (`.exe`/`.com`) binaries under Wine/box64 inside gVisor are **experimental** (`--experimental-wine` or `GWSHELL_EXPERIMENTAL_WINE=1`). Managed coding agents (`claude`, `codex`, `agy`, `opencode`, `hermes`), `.cmd`/`.js`/`.py` bundles, and WSL-native binaries work by default.

## Table of Contents

- [Quick Start](#quick-start)
  - [Windows 11 (PowerShell)](#windows-11-powershell)
  - [Inside WSL2/WSL3](#inside-wsl2wsl3)
  - [Verification](#verification)
- [Key Highlights](#key-highlights)
- [Documentation](#documentation)
- [License](#license)

## Quick Start

### Windows 11 (PowerShell)

```powershell
.\scripts\setup-windows.ps1 -Distro Ubuntu -WithWine
```

Installs `gshell` inside WSL2/WSL3, builds `gwshell.exe` (`x86_64` or `aarch64`), installs `g{claude,codex,agy,opencode}.cmd` shims, wires Orca `profile-state.db`, and installs the `gvisor-sandboxes` Orca plugin.

To also route **Hermes Agent** through persistent WSL2 gVisor sessions:

```powershell
.\scripts\setup-hermes-windows.ps1
```

### Inside WSL2/WSL3

```bash
bash scripts/setup-wsl-backend.sh --with-wine
```

### Verification

```bash
make pre-commit
```

## Key Highlights

- **Non-Disableable Path Guard:** Blocks `.ssh`, `.aws`, `.gnupg`, `.azure`, `.kube`, DPAPI `Microsoft/Protect` & `Credentials`, `Windows/System32`, `Program Files`, and `/mnt/<drive>` roots across both Windows and DrvFS paths.
- **Zero-Argv Secret Staging:** `gwshell-wincred.ps1` transfers secrets via a single-use `0600` tmpfs file (`--stage-secrets` / `--consume-secrets`), keeping stdin as a real ConPTY/TTY and keeping tokens off `argv`, Event ID 4688, and `/proc/*/cmdline`.
- **Full `gshell` Parity from Windows:** Passthrough for `gwshell plugin`, `mcp`, `kube`, `harness`, `ps`, `stop`, `clean`, `daemon`, `session`, and `upgrade`, plus `--git-parent-repo` and bot-only Orca Bot Bridge forwarding.
- **Windows x86/amd64 & arm64 Support:** Detects `PROCESSOR_ARCHITEW6432` accurately even when launched from an x64-emulated parent on ARM64 hosts.

## Documentation

| Guide | Contents |
|---|---|
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | `gwshell-core` modules, 4-mode resolver, multi-arch PE matrix, MCP/kube/plugin/Orca Bot Bridge details, and offline/online behavior |
| [gshell Docs](../gshell/README.md) | Underlying `runsc` + `gshelld` sandbox, egress proxy, and policy engine |

## License

MPL-2.0 — see [../LICENSE](../LICENSE).
