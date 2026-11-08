<div align="center">

# ⚡ RustBridge

### Modern, Blazing-Fast iPhone USB Transfer & File Manager for Linux

[![Rust](https://img.shields.io/badge/Rust-2021-DEA584?style=for-the-badge&logo=rust&logoColor=white)](https://www.rust-lang.org)
[![Platform](https://img.shields.io/badge/Platform-Linux%20%7C%20Pop!_OS%20%7C%20COSMIC-48B9C7?style=for-the-badge&logo=linux&logoColor=white)](https://pop.system76.com)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg?style=for-the-badge)](LICENSE)

*The missing link between Apple iOS and the Linux Desktop.*

</div>

---

## 💡 Why RustBridge?

For years, managing an iPhone on Linux has been painful:
- Standard file managers (`gvfs-afc` / Nautilus) frequently freeze or drop connection during multi-gigabyte transfers.
- Command-line tools like `ifuse` are manual and crash if the screen locks or the USB cable is unplugged.
- Popular GUI managers (3uTools, iMazing) are closed-source, Windows/macOS-only, and riddled with telemetry.

**RustBridge** is a native, modern, open-source Linux desktop app built from scratch in **Rust** to provide a seamless, high-speed, and reliable USB transfer experience between iPhone and Linux.

---

## ✨ Features

- **⚡ 100% Pure Rust Architecture:** Uses native socket communication with `/var/run/usbmuxd`, direct Apple File Conduit (AFC), and pure-Rust TLS (`rustls`). Zero OpenSSL or heavy C dependency bottlenecks!
- **🎨 Modern Hardware-Accelerated UI:** Powered by `egui` and `eframe` with dark-mode aesthetic, Wayland/COSMIC desktop compatibility, and 60fps animations.
- **📱 Real-Time Device Telemetry:** Automatically fetches device name, model, iOS version, live battery percentage, charging state, and storage breakdown (used vs free space).
- **📸 Camera Roll & Media Explorer:** Browse your DCIM directory, filter by Photos (`.heic`, `.jpg`), Videos (`.mov`, `.mp4`), or Archives (`.7z`, `.zip`), with multi-selection and one-click bulk export.
- **📦 App File Sharing (HouseArrest):** Direct access to files stored inside document-sharing iOS apps (VLC, Documents by Readdle, Google Chrome, Acrobat, etc.).
- **🚀 High-Throughput Streaming:** Streams large files directly over USB at native cable speeds with a live speed meter (`MB/s`), byte counter, and ETA countdown.
- **💻 Dual Interface (GUI + CLI):** Comes with a built-in command-line mode (`rustbridge info`, `rustbridge list`) for terminal power users and script automation.

---

## 🖥️ User Interface Preview

```
┌────────────────────────────────────────────────────────────────────────┐
│  ⚡ RustBridge v0.1.0                            [● iPhone Connected]  │
├──────────────────────────┬─────────────────────────────────────────────┤
│ 📱 Salah's iPhone        │  📁 Camera Roll (DCIM)    📦 App File Share │
│  Model: iPhone 13 Pro    ├─────────────────────────────────────────────┤
│  iOS: 17.5.1             │  [ ] IMG_4520.HEIC   4.2 MB   Today 11:30   │
│  Battery: 84% ⚡         │  [ ] IMG_4521.MOV  142.0 MB   Today 11:32   │
│  Storage: 82 GB / 128 GB │  [x] AllCollege.7z 139.0 GB   Oct 29 20:20  │
│  [=========>     ]       ├─────────────────────────────────────────────┤
│                          │  Save to: /home/salah/Downloads [📁 Browse] │
│  Quick Actions:          │  Transfer Speed: 42.5 MB/s | ETA: 01:24     │
│  • Select All Files      │  [=======================>        ] 68%     │
│  • Clear Selection       │                                             │
│  • ⏏ Eject Device        │  [ Cancel ]               [ ⬇ Download (1) ]│
└──────────────────────────┴─────────────────────────────────────────────┘
```

---

## 🚀 Quick Start

### Prerequisites
Make sure `usbmuxd` is installed on your Linux system:
```bash
# Ubuntu / Pop!_OS / Debian
sudo apt install -y usbmuxd libimobiledevice-utils

# Fedora
sudo dnf install -y usbmuxd libimobiledevice

# Arch Linux
sudo pacman -S usbmuxd libimobiledevice
```

### Build and Run from Source
```bash
git clone https://github.com/your-username/RustBridge.git
cd RustBridge

# Run GUI
cargo run --release

# Or run CLI commands
cargo run --release -- info
cargo run --release -- list /DCIM
```

### Install Globally
```bash
cargo install --path .
```

To add the desktop shortcut to your application menu:
```bash
cp rustbridge.desktop ~/.local/share/applications/
```

---

## 🛠️ Architecture

```mermaid
flowchart TD
    subgraph UI ["GUI & Presentation Layer"]
        A[egui / eframe App] --> B[Device Card & Telemetry]
        A --> C[Dual-Tab File Explorer]
        A --> D[Live Transfer Progress Engine]
    end

    subgraph Core ["RustBridge Core Engine"]
        E[ActiveSession] --> F[UsbmuxClient /var/run/usbmuxd]
        E --> G[LockdownClient Port 62078]
        G --> H[rustls Pure-Rust TLS Engine]
        E --> I[AfcClient Apple File Conduit]
        E --> J[HouseArrest App Sandbox Protocol]
    end

    subgraph iOS ["Physical iPhone via USB"]
        K[Lightning / USB-C Cable]
        F <--> K
        I <--> K
    end

    UI --> Core
```

---

## 💻 CLI Commands

RustBridge also functions as a terminal tool:

```bash
# Inspect connected device status, battery, and storage
rustbridge info

# List files in DCIM camera roll
rustbridge list /DCIM

# List files inside an album folder
rustbridge list /DCIM/100APPLE
```

---

## 🔒 Security & Privacy
- **Zero Cloud Uploads:** All data stays 100% local on your machine and iPhone.
- **Mutual TLS Verification:** Directly validates and uses device pairing certificates managed securely by the standard `usbmuxd` lockdown store (`/var/lib/lockdown`).

---

## 📄 License
This project is licensed under the [MIT License](LICENSE).
