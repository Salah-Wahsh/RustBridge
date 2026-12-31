<div align="center">

# ⚡ RustBridge

### Reliable, Pure-Rust iPhone USB Transfer & File Manager for Linux (GUI + CLI)

[![CI](https://github.com/Salah-Wahsh/RustBridge/actions/workflows/ci.yml/badge.svg)](https://github.com/Salah-Wahsh/RustBridge/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/Rust-2021-DEA584?style=for-the-badge&logo=rust&logoColor=white)](https://www.rust-lang.org)
[![Platform](https://img.shields.io/badge/Platform-Linux%20%7C%20Pop!_OS%20%7C%20COSMIC-48B9C7?style=for-the-badge&logo=linux&logoColor=white)](https://pop.system76.com)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg?style=for-the-badge)](LICENSE)

*Fast, crash-safe USB file transfers between iOS and the Linux Desktop — without OpenSSL or `libimobiledevice` FFI bottlenecks.*

</div>

---

## 💡 Why RustBridge?

Managing an iPhone on Linux has historically been fragile:
- Standard file managers (`gvfs-afc` / Nautilus) frequently freeze or drop multi-gigabyte transfers, leaving corrupt half-written files.
- Mounting via `ifuse` is manual and stalls when the iPhone screen locks or the USB cable shifts.
- Proprietary GUI managers (3uTools, iMazing) are closed-source, Windows/macOS-only, and bundled with telemetry.

**RustBridge** is a native open-source Linux app written from scratch in **Rust** with a hardened pure-Rust protocol stack, atomic transfers, non-blocking UI, and full automated test coverage.

---

## ✨ Features

- **⚡ 100% Pure Rust Protocol Stack:** Talks directly to `/var/run/usbmuxd`, `lockdownd`, `rustls` (TLS 1.2 mutual auth), `InstallationProxy`, `HouseArrest`, and Apple File Conduit (`AFC`).
- **🛡️ Atomic & Verified Transfers:** Streams into `.part` temp files in the destination directory, flushes + `fsync`s, checks exact byte size against `st_size`, optionally verifies on-disk SHA-256 (`--verify` / UI toggle), and commits with an atomic `rename(2)`. Cable unplugs, `ENOSPC`, or cancellations never leave corrupt partial files behind.
- **🚀 Built for Huge Archives & 10,000+ Photo Libraries:** Full 64-bit file sizes/offsets for `>4 GB` and `100+ GB` archives, fixed `1 MiB` streaming buffers (`O(1)` memory), allocation-light directory scanning with progress & cancellation, and virtualized table rendering (`ScrollArea::show_rows`).
- **🎨 Non-Blocking Modern GUI:** Zero I/O on the `egui`/`eframe` render thread, multi-device switcher when >1 iOS device is attached, automatic device detection/reconnect, and live **Pause / Resume / Cancel / Retry** transfer controls.
- **📦 App File Sharing (HouseArrest):** Unified **All App Downloads** scanner plus per-app browsing for document-sharing iOS apps (VLC, Brave, Chrome, Documents, etc.) with automatic duplicate-filename handling.
- **💻 Scriptable CLI:** Full terminal interface (`devices`, `info`, `list`, `apps`, `list-app`, `pull`, `pull-app`) with `--udid`, `--verify`, `--overwrite`, `--skip-existing`, proper exit codes, and actionable recovery hints.

---

## 🚀 Quick Start

### Prerequisites
Install `usbmuxd` (and optionally `libimobiledevice-utils` for initial pairing with `idevicepair pair`):
```bash
# Ubuntu / Pop!_OS / Debian
sudo apt install -y usbmuxd libimobiledevice-utils

# Fedora
sudo dnf install -y usbmuxd libimobiledevice

# Arch Linux
sudo pacman -S usbmuxd libimobiledevice
```

To build from source on Linux, also ensure Wayland/X11/GTK dev headers are installed:
```bash
sudo apt install -y libwayland-dev libxkbcommon-dev libgtk-3-dev
```

### Build and Run
```bash
git clone https://github.com/Salah-Wahsh/RustBridge.git
cd RustBridge

# Launch GUI
cargo run --release

# Or run CLI commands
cargo run --release -- devices
cargo run --release -- info
cargo run --release -- list /DCIM
```

### Install Globally
```bash
cargo install --path .
cp rustbridge.desktop ~/.local/share/applications/
```

---

## 💻 CLI Reference

```bash
# List all USB-connected iOS devices (IDs and UDIDs)
rustbridge devices

# Inspect device telemetry (name, model, iOS version, battery, storage)
rustbridge info [--udid <UDID>]

# List files in DCIM or any AFC directory
rustbridge list /DCIM/100APPLE [--udid <UDID>]

# List installed apps with UIFileSharingEnabled
rustbridge apps [--udid <UDID>]

# List files inside an app's Documents container
rustbridge list-app org.videolan.vlc-ios /Documents [--udid <UDID>]

# Atomically download a file via AFC with SHA-256 verification
rustbridge pull /DCIM/100APPLE/IMG_0001.HEIC ./downloads/ --verify

# Atomically download a file from an app sandbox (e.g., VLC)
rustbridge pull-app org.videolan.vlc-ios /Documents/archive.7z ./ --verify --overwrite
```

Flags:
- `-u, --udid <UDID>`: Target a specific device when multiple iOS devices are attached.
- `--verify`: Compute streaming SHA-256 and verify written bytes on disk before atomic rename.
- `--overwrite`: Atomically replace an existing local file (default auto-renames `file (1).ext`).
- `--skip-existing`: Skip download if the local destination already exists.

---

## 🧪 Testing & Quality Checks

RustBridge includes a deterministic in-memory mock `usbmuxd` / `lockdownd` / `HouseArrest` / `AFC` transport with fault injection (fragmented I/O, cable unplug, premature EOF, locked/untrusted device, malformed frames, `>4 GiB` 64-bit offsets, cancellation, and pause/resume), so the full suite runs without a physical iPhone attached:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

---

## 🏗️ Architecture

See [ARCHITECTURE.md](ARCHITECTURE.md) for a detailed breakdown of the protocol stack, wire framing bounds, atomic transfer guarantees, non-blocking GUI concurrency model, error taxonomy, and mock testing architecture.

---

## 🔒 Security & Privacy
- **100% Local:** Zero telemetry, zero cloud uploads — all traffic stays on the local USB cable.
- **Mutual TLS 1.2:** Authenticates with the device using pairing records managed by `usbmuxd` (`/var/lib/lockdown`).
- **Path Safety:** Sanitizes remote filenames to block directory traversal while preserving Unicode filenames.

---

## 🔧 Troubleshooting

- **`usbmuxd is unavailable`:** Start the daemon (`sudo systemctl start usbmuxd`) and ensure your USB cable supports data transfer.
- **`Device is locked` or `Pairing required`:** Unlock your iPhone, tap **Trust This Computer**, or run `idevicepair pair` once to create the pairing record in `/var/lib/lockdown`.
- **Blank/missing app files:** Only iOS apps that declare `UIFileSharingEnabled` expose their `/Documents` container over Apple's HouseArrest protocol.

---

## 📄 License
This project is licensed under the [MIT License](LICENSE).
