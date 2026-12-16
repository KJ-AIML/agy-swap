<div align="center">

<img src="docs/media/agy-swap-icon.png" width="128" alt="AGY Swap icon: an emerald PHOSPHOR 7x7 LED matrix on a matte obsidian hardware face">

# AGY Swap

**Switch between separate Google Antigravity workspaces and accounts in one click — without touching OAuth tokens.**<br>
A native macOS and Windows menu-bar profile switcher and paired CLI, built in Rust with GPUI.

[![macOS 13+](https://img.shields.io/badge/macOS-13%2B-242A33?style=flat-square&logo=apple&logoColor=white)](#macos)
[![Windows 10/11](https://img.shields.io/badge/Windows-10%2F11-243EB5?style=flat-square&logo=windows11&logoColor=white)](#windows)
[![Rust 1.99](https://img.shields.io/badge/Rust-1.99%20%C2%B7%20Ed.%202024-CE422B?style=flat-square&logo=rust&logoColor=white)](rust-toolchain.toml)
[![GPUI](https://img.shields.io/badge/UI-GPUI%2C%20no%20web%20view-10B981?style=flat-square)](https://github.com/zed-industries/zed/tree/main/crates/gpui)
[![License: MIT](https://img.shields.io/badge/license-MIT-199e70?style=flat-square)](LICENSE)

<p>
  <b><a href="#install">Install</a></b> · <a href="#highlights">Highlights</a> · <a href="#how-it-works">Architecture</a> · <a href="#cli">CLI</a> · <a href="#safety-privacy-and-responsible-use">Safety &amp; ToS</a> · <a href="docs/architecture-tour.md">Isokit Tour</a>
</p>

<br>

<img src="docs/media/agy-swap-demo.gif" width="820" alt="AGY Swap animated walkthrough showing Dark Overview, Local Activity 5h timers, PHOSPHOR Orb Lab, App Settings, and Light Overview">

<sub>Native GPU-rendered GPUI popover (no Electron, no WebView, ~4 MB release bundle) — Dark &amp; Light themes, local usage timers, and per-profile PHOSPHOR LED orbs.</sub>

</div>

> [!IMPORTANT]
> **Responsible Use &amp; Google Antigravity Terms:** AGY Swap launches the **unmodified official Antigravity app** inside standard isolated OS profile directories (`--user-data-dir` / `HOME`) and **never** reads OAuth tokens, modifies binaries, or proxies models. It is designed solely for managing your own legitimate separate Google accounts (for example, **Work** vs. **Personal** or **Client** profiles) on one machine. **Do not** use AGY Swap to circumvent quotas or rate limits, pool/share individual entitlements across multiple users, or otherwise violate the [Google Antigravity Terms of Service](https://antigravity.google/terms/).

## What it is

Working across separate Google Antigravity accounts (such as a Google Workspace work account and a personal account) usually means signing out, clearing caches, or juggling fragile shell wrappers. **AGY Swap** sits quietly in your macOS Menu Bar (or Windows System Tray) and launches each profile inside its own isolated `--user-data-dir` and profile directory while keeping your primary OS profile untouched.

Built with [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui) and structured using [`rust-product-skills`](https://github.com/KJ-AIML/rust-product-skills) (`L0`–`L5` layered workspace, zero `unsafe`, zero `.unwrap()`/`panic!`, enforced by `xtask verify`), AGY Swap provides **honest local telemetry** — rolling 5-hour activity timers (`H:MM`) and exact 7-day call/token counts parsed purely from local transcripts — with **zero OAuth token reads** and zero private API scraping.

## Highlights

- **One-click profile switching &amp; side-by-side workspaces.** Switch cleanly between Work, Personal, or Client profiles (`Switch Active` closes the previous window and opens the next) or open two profiles side-by-side (`Open Alongside`) with live `LIVE` / `READY` / `PAUSED` status detection.
- **Independent `agy` CLI multi-profile switching.** Keep your Antigravity Desktop App on Account A while running the official `agy` CLI on Account B simultaneously (`agswitch cli use <profile>` + `agys` / `agy` wrapper, or one-click **`Use CLI`** in the Desktop popover) — zero OAuth token reads, zero binary patching.
- **macOS Shell HOME Bridge (no Keychain errors in terminal).** Keeps Antigravity's own app process strictly isolated under `<profile>` (zero `SSH_CONNECTION` spoofing, zero shared Keychain leakage), while a managed `.zshenv` / `.bashrc` bridge restores your primary `HOME`, `XDG_*`, and macOS Keychain inside interactive terminals and agent shells so `gh`, `git`, `ssh`, `cargo`, and `npm` work across every profile with zero `"Keychain Not Found"` popups.
- **Isolated profiles by default (optional Shared Chats).** New profiles start completely isolated (`UserData`, chats, skills, and login vaults separated). Power users can explicitly opt in to **Shared Chats** per profile via POSIX symlinks (macOS) or NTFS directory junctions (Windows).
- **Honest local 5-hour activity timers — never guessed `%`.** Displays hardware dot-matrix countdown clocks (`5:00 ready` → `2:26 left`) and segmented LED bars for **Gemini Models** and **Claude &amp; GPT**, plus exact 5h/7d call counts, token totals, and detected model IDs read purely from local `transcript.jsonl`.
- **Custom PHOSPHOR LED Orbs + Dark/Light themes + Hide Emails.** Pick from 12 GPU-rendered dot-matrix animations across 5 phosphor themes, switch between **Full** (`680×524`) and **Compact** (`320×420`), **Samo Obsidian (Dark)** and **Samo Alabaster (Light)**, plus a one-click **Hide Emails** toggle for screen sharing and built-in GitHub Releases update tracking.
- **Safe Sandbox Mode.** Test every UI page, CLI command, and profile flow without touching your live Antigravity session via `--sandbox` and `./scripts/test-safe.sh` (macOS) or `.\scripts\test-safe.ps1` (Windows).

<table>
  <tr>
    <td width="50%"><img src="docs/media/overview-dark.png" alt="AGY Swap Overview in Dark mode (Samo Obsidian): left Switch Account deck and right Local 5h Window Timer inspector"></td>
    <td width="50%"><img src="docs/media/overview-light.png" alt="AGY Swap Overview in Light mode (Samo Alabaster): crisp high-contrast dot-matrix timers and segmented LED bars"></td>
  </tr>
  <tr>
    <td align="center"><sub><b>Overview — Dark (Obsidian)</b> · 5h rolling timers &amp; quick controls</sub></td>
    <td align="center"><sub><b>Overview — Light (Alabaster)</b> · Instant theme switch in Settings</sub></td>
  </tr>
  <tr>
    <td width="50%"><img src="docs/media/local-activity.png" alt="Local Activity page showing Gemini Models and Claude &amp; GPT Models 5-hour rolling timers alongside exact detected model IDs"></td>
    <td width="50%"><img src="docs/media/orb-lab.png" alt="PHOSPHOR GPU Lab with 12 animated LED dot-matrix patterns across 5 phosphor themes"></td>
  </tr>
  <tr>
    <td align="center"><sub><b>Local Activity</b> · Exact 5h timers &amp; detected models (zero OAuth)</sub></td>
    <td align="center"><sub><b>PHOSPHOR Orb Lab</b> · Custom per-profile GPU LED matrix</sub></td>
  </tr>
</table>

### Compact mode & App Settings

<table>
  <tr>
    <td width="38%" align="center"><img src="docs/media/compact-mode.png" width="260" alt="AGY Swap Compact Switcher-only mode (320x420)"></td>
    <td width="62%" align="center"><img src="docs/media/settings-dark.png" alt="AGY Swap App Settings showing Appearance, Layout, Privacy Hide Emails, and Tools"></td>
  </tr>
  <tr>
    <td align="center"><sub><b>Compact Mode</b> · Switcher-only deck</sub></td>
    <td align="center"><sub><b>App Settings</b> · Theme, Layout &amp; Hide Emails</sub></td>
  </tr>
</table>

## How it works

Every UI button and CLI command flows through the same `L4 Engine::execute` entrypoint — enforced by `cargo run -p xtask -- verify`.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/media/architecture-isokit-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/media/architecture-isokit-light.png">
    <img src="docs/media/architecture-isokit-light.png" width="860" alt="Clarify isokit isometric architecture diagram showing AGY Swap GPUI/CLI dispatching commands through L4 Engine R1-R5 Guard, L2 Domain 5h Timer, L3 Store, and isolated L5 Vault">
  </picture>
  <br>
  <sub>Interactive isometric architecture built with <a href="https://github.com/KJ-AIML/clarify">Clarify</a> (<code>isokit</code>) — open or render <a href="docs/architecture-tour.md"><code>docs/architecture-tour.md</code></a> to step through all 4 stages.</sub>
</p>

| Layer | Crate | Role |
| :---: | :--- | :--- |
| `L0` | `agswitch-primitives` | Zero-dependency value types (`ProfileId`, `RuleId`, `AccountTier`, `AppError`, `RuntimeOs`) |
| `L1` | `agswitch-spec` | Shared typed commands, snapshots, and `DashboardSnapshot` contracts |
| `L2` | `agswitch-domain` | Pure deterministic logic: rotation policy, `transcript.jsonl` parser, 5h timer math, cmdline matcher |
| `L3` | `agswitch-store` | Atomic JSON persistence for profile metadata, cooldowns, and redacted audit log |
| `L4` | `agswitch-engine` | `Engine::execute`, default-deny `CommandRegistry`, `CatchUnwind` panic boundary, `R1`–`R5` gates |
| `L5` | `agswitch-integrations` | OS adapters: process spawning/matching, POSIX symlinks / Windows NTFS junctions, safe sandbox |
| `App` | `agswitch-desktop` · `agswitch-cli` | Native GPUI Menu Bar / Tray app + paired `agswitch` CLI |

## Install

Pre-built downloads are published on [GitHub Releases](https://github.com/KJ-AIML/agy-swap/releases), or you can build from source.

### macOS

Requires macOS 13+ (Apple Silicon tested), Xcode Command Line Tools (`xcode-select --install`), and [rustup](https://rustup.rs) (toolchain pinned in [`rust-toolchain.toml`](rust-toolchain.toml)).

**Pre-built:** download `AGY-Swap-v0.1.5-macos-arm64.dmg` (and optional `agswitch-cli-v0.1.5-macos-arm64.tar.gz`) from [GitHub Releases](https://github.com/KJ-AIML/agy-swap/releases), verify against `SHA256SUMS-macos-arm64.txt`, and drag **AGY Swap** into `/Applications`.

**From source:**
```sh
git clone https://github.com/KJ-AIML/agy-swap.git
cd agy-swap
./scripts/package-macos.sh --install
```

This compiles `--release` with thin LTO, bundles `AGY Swap.app` (`LSUIElement = true` so it lives cleanly in the Menu Bar with no Dock clutter), builds `dist/AGY-Swap-v<version>-macos-arm64.dmg`, signs ad hoc, and installs both `/Applications/AGY Swap.app` and `~/.local/bin/agswitch`.

To run straight from source without installing:
```sh
cargo run --release -p agswitch-desktop          # live mode
cargo run -p agswitch-desktop -- --sandbox       # isolated sandbox (never touches live Antigravity)
```

### Windows

Requires Windows 10/11 (`x86_64`).

**Pre-built:** download `AGY-Swap-v0.1.5-windows-x86_64.zip` from [GitHub Releases](https://github.com/KJ-AIML/agy-swap/releases), check it against `SHA256SUMS-windows-x86_64.txt`, extract it anywhere, and run `AGY Swap\agswitch-desktop.exe`. The app lives in the System Tray (on Windows 11, new tray icons start in the `^` overflow; drag it onto the taskbar to pin it). `AGY Swap\agswitch.exe` is the CLI.

```powershell
(Get-FileHash .\AGY-Swap-v0.1.5-windows-x86_64.zip -Algorithm SHA256).Hash.ToLower()
Get-Content .\SHA256SUMS-windows-x86_64.txt
```

**From source:** requires Visual Studio Build Tools (Desktop development with C++ + Windows SDK) and [rustup](https://rustup.rs) (MSVC toolchain pinned in [`rust-toolchain.toml`](rust-toolchain.toml)).

```powershell
git clone https://github.com/KJ-AIML/agy-swap.git
cd agy-swap
.\scripts\package-windows.ps1 -Install
```

This compiles `--release` with thin LTO, embeds the app icon and version info, builds `dist\AGY-Swap-v<version>-windows-x86_64.zip` plus `dist\SHA256SUMS-windows-x86_64.txt`, and (with `-Install`) installs to `%LOCALAPPDATA%\Programs\AGY Swap\` with a Start Menu shortcut. No Administrator rights are needed. Omit `-Install` to only build the zip. If script execution is disabled, run `powershell -ExecutionPolicy Bypass -File .\scripts\package-windows.ps1`.

To run straight from source without installing:
```powershell
cargo run --release -p agswitch-desktop          # live mode
cargo run -p agswitch-desktop -- --sandbox       # isolated sandbox (never touches live Antigravity)
```

<table>
  <tr>
    <td width="50%"><img src="docs/media/windows-overview-dark.png" alt="AGY Swap on Windows 11 in Dark mode, anchored above the System Tray"></td>
    <td width="50%"><img src="docs/media/windows-overview-light.png" alt="AGY Swap on Windows 11 in Light mode"></td>
  </tr>
  <tr>
    <td align="center"><sub><b>Windows 11 — Dark</b> · DirectX GPUI popover above the tray</sub></td>
    <td align="center"><sub><b>Windows 11 — Light</b> · sandbox demo data</sub></td>
  </tr>
</table>

## CLI

Both the desktop app and the `agswitch` CLI share the exact same `Engine` and audit trail:

```sh
agswitch status                          # active desktop & CLI profiles, 5h timers, 7d calls/tokens
agswitch status --json                   # machine-readable snapshot
agswitch next                            # switch to next available profile (skips paused)
agswitch switch <profile-id>             # switch active Antigravity window
agswitch open <profile-id>               # open alongside active session
agswitch cooldown <profile-id>           # toggle local 5h pause reminder
agswitch share <profile-id> --enabled=true  # opt in to Shared Chats symlink/junction
agswitch audit --limit 20                # inspect redacted R1–R5 audit log

# Independent `agy` CLI multi-profile switching (separate from Desktop App)
agswitch cli use <profile>               # set active `agy` CLI profile (matches id or name)
agswitch cli login --profile <profile>   # sign in official `agy` CLI under an isolated profile
agswitch cli status                      # check active `agy` CLI login status
agswitch cli usage                       # check active `agy` CLI quota
agswitch cli run [--profile <p>] -- ...  # run official `agy` CLI under active or one-shot profile
agswitch cli shell-init                  # print `agys()` / `agy()` shell wrapper for ~/.zshrc
```

## Safety, privacy, and responsible use

AGY Swap enforces five non-negotiable engine rules (`R1`–`R5`), verified automatically by unit tests and `./scripts/test-safe.sh`:

| Rule | Guarantee |
| :---: | :--- |
| **R1** | Primary OS Antigravity profile is **never** deleted or login-reset on disk (can only be hidden from the list). |
| **R2** | **Zero OAuth access.** AGY Swap never reads, logs, copies, or transmits Google OAuth tokens or calls private Google APIs. Paths and tokens are scrubbed from the audit log. |
| **R3** | Every command runs behind a `CatchUnwind` panic boundary — no panic can crash the app or corrupt JSON state. |
| **R4** | Destructive actions (deleting an isolated vault on disk, resetting Google login) require explicit confirmation (`--yes` in CLI or modal confirm in UI). |
| **R5** | Default-deny `CommandRegistry` with centralized audit logging for every mutation. |

### Terms alignment (`antigravity.google/terms`)

- **Unmodified runtime only:** AGY Swap launches the official Antigravity application directly and never patches binaries, extracts credentials, or proxies model requests.
- **Individual workspace separation:** Intended for switching between your own separate accounts (e.g., work and personal) on a single machine — never for sharing/pooling individual entitlements across multiple users or circumventing service limits.

## Development & verification

```sh
# Full safe verification: layer DAG + purity + clippy (-D warnings) + unit tests + 10 sandbox E2E checks
./scripts/test-safe.sh          # macOS
.\scripts\test-safe.ps1         # Windows (PowerShell)

# Architectural & lint gates only
cargo run -p xtask -- verify
```

## Architecture docs

- [docs/architecture-tour.md](docs/architecture-tour.md) — Interactive Clarify (`isokit`) architecture tour
- [docs/decisions/ADR-001-agswitch-design.md](docs/decisions/ADR-001-agswitch-design.md) — Core design decisions & `R1`–`R5` specification
- [docs/plans/2026-11-24-agswitch-p1-plan.md](docs/plans/2026-11-24-agswitch-p1-plan.md) — Implementation plan & cross-platform considerations

## License

[MIT](LICENSE) — independent open-source utility, not affiliated with or endorsed by Google.
