# RustBridge Architecture

RustBridge is a pure-Rust Linux desktop (GUI) and command-line (CLI) client for transferring files from iOS devices over USB. It communicates directly with Linux's `usbmuxd` daemon without linking against `libimobiledevice` or OpenSSL.

---

## 1. Layered Module Architecture

```mermaid
flowchart TD
    subgraph Presentation ["Presentation Layer"]
        GUI["src/gui/ (egui + eframe)"]
        CLI["src/cli.rs (ExitCode + Injectable I/O)"]
    end

    subgraph Transfer ["Resilient Transfer Engine"]
        TX["src/core/transfer.rs\nAtomic .part + fsync + rename\nSHA-256 verify • Pause/Cancel • ConflictPolicy"]
    end

    subgraph Protocol ["Pure-Rust iOS Protocol Stack"]
        LD["src/core/lockdown.rs\nActiveSession • LockdownClient\nHouseArrest • InstallationProxy"]
        AFC["src/core/afc.rs\nAfcClient (CFA6LPAA framing)\nTyped AfcErrorCode • 64-bit offsets"]
        TLS["src/core/tls.rs\nrustls TLS 1.2 Mutual Auth\nNo-SNI • PEM/DER Pairing Certs"]
        MUX["src/core/usbmux.rs\nUsbmuxClient (v1 XML Plist)"]
    end

    subgraph Transport ["Transport Abstraction"]
        TR["src/core/transport.rs\nUsbmuxTransport & ByteStream traits"]
        UNIX["UnixSocketTransport\n/var/run/usbmuxd"]
        MOCK["tests/common/mod.rs\nMockTransport + Fault Injection"]
    end

    GUI --> TX
    GUI --> LD
    CLI --> TX
    CLI --> LD
    TX --> AFC
    TX --> LD
    LD --> AFC
    LD --> TLS
    LD --> MUX
    MUX --> TR
    TR --> UNIX
    TR --> MOCK
```

---

## 2. Protocol Stack & Framing Safety

Every layer above the raw stream enforces explicit wire bounds, sequence matching, and typed error propagation so corrupted or adversarial packets can never panic or trigger unbounded allocations (`OOM`):

| Layer | Wire Framing | Safety Invariants |
| :--- | :--- | :--- |
| **`usbmuxd`** (`src/core/usbmux.rs`) | 16-byte little-endian header (`len`, `version=1`, `msg=8`, `tag`) + XML plist body | `resp_len >= 16`, `body_len <= 16 MiB`, response `tag` validated against sent `tag`, checked `u32` conversion |
| **`lockdownd`** (`src/core/lockdown.rs`) | 4-byte big-endian length prefix + XML plist body (over TCP port `62078` via `usbmuxd`) | `1 <= resp_len <= 16 MiB`, explicit `"Error"` key mapping (`PasswordProtected` → `DeviceLocked`, `InvalidHostID` → `PairingRequired`), bounded `InstallationProxy` browse loop (`<= 4096` packets) |
| **TLS 1.2** (`src/core/tls.rs`) | `rustls` (backed by `ring`) wrapping `BoxedStream` | Supports PEM and DER pairing records; uses `127.0.0.1` as `ServerName` so `rustls` omits SNI (required by iOS `lockdownd`); drives handshake to completion via `complete_io` before returning; `AnyStream::Tls(Box<TlsStream>)` avoids enum bloat |
| **AFC / HouseArrest** (`src/core/afc.rs`) | 40-byte little-endian header (`CFA6LPAA` magic, `entire_len`, `this_len`, `packet_num`, `op`) + header data + payload | Magic validated, `this_len >= 40`, `entire_len >= this_len`, `header_data <= 16 MiB`, `payload <= 64 MiB`, `packet_num` sequence verified, full 28-variant `AfcErrorCode` decoding, 64-bit `u64`/`i64` sizes & offsets for `>4 GiB` / `100+ GiB` archives |

### Why `lockdownd` Uses `stream: Option<AnyStream>`
During `StartSession`, `lockdownd` upgrades an existing plaintext `usbmuxd` tunnel into TLS 1.2 in-place. Storing `Option<AnyStream>` allows taking ownership of the underlying `BoxedStream` cleanly without allocating a dummy socketpair; if the TLS handshake fails, the stream stays `None` and any subsequent call returns a clean `DeviceDisconnected` error.

---

## 3. Atomic Transfer Pipeline & Data Integrity

Both the GUI and CLI delegate file downloads to a single shared implementation in `src/core/transfer.rs`:

1. **Filename Sanitization (`sanitize_filename`)**: Strips path separators, rejects `.`, `..`, and empty names (preventing path traversal from untrusted app sandboxes) while preserving full Unicode filenames (Arabic, CJK, emoji, accented characters).
2. **Conflict Resolution (`ConflictPolicy`)**: Defaults to `AutoRename` (`report.pdf` → `report (1).pdf`) so bulk multi-app exports never silently overwrite files with colliding names. CLI users can opt into `--overwrite` or `--skip-existing`.
3. **Atomic Write Protocol (`TempFileGuard`)**:
   - Opens an exclusive temp file (`create_new(true)`) in the **same destination directory** (`.rustbridge.<pid>.<seq>.part`) so the final `rename(2)` is guaranteed atomic on POSIX filesystems.
   - Streams fixed `1 MiB` AFC chunks through a `256 KiB` `BufWriter` (constant `O(1)` memory regardless of whether the file is 4 KB or 140 GB).
   - Calls `writer.flush()` and `file.sync_all()` to catch buffered `ENOSPC` / I/O errors before committing.
   - Verifies `bytes_written == expected_size` (`st_size` from `AFC_OP_GET_FILE_INFO`) to reject premature EOF / truncated streams (`RustBridgeError::IntegrityMismatch`).
   - When `--verify` / **Verify SHA-256** is enabled, hashes bytes on-the-fly with `ring::digest::SHA256` during streaming and reads back the synced `.part` file before rename to verify on-disk integrity.
   - Atomically renames `.part` → final destination path and disarms the RAII `TempFileGuard`. On any error, cable unplug, disk-full (`ENOSPC`), or user cancel, `Drop` immediately deletes the `.part` file.

---

## 4. Concurrency & UI Responsiveness Model

The `egui` / `eframe` render loop (`src/gui/app.rs`) **never performs blocking USB, socket, or filesystem I/O**:

- **Event-Driven Background Workers**: Device discovery, `lockdownd`/TLS handshakes, DCIM/HouseArrest scans, folder pickers (`rfd`), and multi-GB transfers execute on worker threads that send `BackgroundEvent` messages over an `mpsc` channel and immediately wake the UI via `egui::Context::request_repaint()`.
- **Cancellable Scans with Stale-Result Rejection**: Every directory or all-apps scan receives a monotonic `scan_id` and its own `Arc<AtomicBool>` cancel token. Switching tabs or albums cancels the previous scan and discards late events with older IDs.
- **Allocation-Light Large Library Scanning**: `AfcClient::stat_entry` parses `st_size`, `st_ifmt`, and `st_mtime` directly from the null-delimited response buffer without allocating a per-file `HashMap`, emitting progress every 64 entries.
- **Virtualized Table Rendering**: `src/gui/views/file_explorer.rs` caches `filtered_indices: Vec<usize>` (recomputed only when entries, filter, or search text change) and renders rows with `ScrollArea::vertical().show_rows(...)`, maintaining `O(visible rows)` frame cost even on 10,000+ photo albums.
- **Zero-CPU Pause/Resume**: `TransferControl` combines an `AtomicBool` cancel flag with a `(Mutex<bool>, Condvar)` pause gate so paused transfers sleep cleanly without spin-waiting and exclude paused duration from speed/ETA calculations.
- **Reconnect & Multi-Device Selection**: `ActiveSession::reconnect()` re-queries `usbmuxd` by UDID to recover cleanly when USB replugging assigns a new `DeviceID`. When multiple iOS devices are attached, both the GUI header selector and CLI `--udid <UDID>` allow explicit targeting.

---

## 5. Structured Error Taxonomy (`src/core/error.rs`)

Production code contains **zero** `.unwrap()`, `.expect()`, or unchecked panics. All fallible paths return `Result<T, RustBridgeError>`:

- **Transport & OS Classification**: `BrokenPipe`, `ConnectionReset`, `ConnectionAborted`, and `UnexpectedEof` map to `DeviceDisconnected`; Linux `ENOSPC` (errno `28`) / `EDQUOT` (errno `122`) / `StorageFull` map to `DiskFull`; permission errors map to `PermissionDenied`.
- **Actionable Recovery Hints**: `RustBridgeError::user_hint()` and `is_retryable()` power both CLI stderr hints and the GUI's one-click **Reconnect** / **Retry** actions.

---

## 6. Deterministic Testing Strategy (No Physical iPhone Required)

Because `UsbmuxClient`, `LockdownClient`, `ActiveSession`, and `run_cli_with_transport` depend on the `UsbmuxTransport` and `ByteStream` traits rather than hard-coded `/var/run/usbmuxd` sockets, the test suite (`tests/`) runs a complete in-process mock `usbmuxd` + `lockdownd` + `InstallationProxy` + `HouseArrest` + `AFC` server over `UnixStream::pair()`:

- **`FragmentedStream`**: Caps every socket `read()` and `write()` to 5–7 bytes to prove framing survives arbitrary partial I/O.
- **Fault Injection**: Deterministically triggers cable unplug mid-transfer, premature EOF truncation, `PasswordProtected` / `InvalidHostID` errors, missing/corrupt pairing records, corrupted wire headers (`u32::MAX` length, bad magic, header underflow, sequence mismatch), and `NoSpaceLeft`.
- **64-Bit Virtual Files**: Sparse pattern files test `>4 GiB` (`5 GiB`) metadata, 64-bit seeking past `u32::MAX`, and streaming without consuming gigabytes of CI disk or RAM.
