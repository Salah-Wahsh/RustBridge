use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use ring::digest::{Context, SHA256};

use crate::core::afc::{AfcClient, AfcFileInfo, AFC_FOPEN_RDONLY};
use crate::core::error::{Result, RustBridgeError};
use crate::core::lockdown::ActiveSession;

pub const DEFAULT_CHUNK_SIZE: u64 = 1024 * 1024; // 1 MiB
const WRITE_BUF_CAPACITY: usize = 256 * 1024; // 256 KiB
const PROGRESS_INTERVAL_MS: u128 = 80;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// How to handle an existing file at the destination path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConflictPolicy {
    /// Keep both files by appending ` (1)`, ` (2)`, etc.
    #[default]
    AutoRename,
    /// Atomically replace the existing destination file.
    Overwrite,
    /// Leave the existing file untouched and skip downloading.
    Skip,
}

#[derive(Debug, Clone)]
pub struct TransferOptions {
    pub chunk_size: u64,
    pub conflict_policy: ConflictPolicy,
    /// Compute streaming SHA-256 and read back the flushed temp file before atomic rename.
    pub verify_checksum: bool,
}

impl Default for TransferOptions {
    fn default() -> Self {
        Self {
            chunk_size: DEFAULT_CHUNK_SIZE,
            conflict_policy: ConflictPolicy::AutoRename,
            verify_checksum: false,
        }
    }
}

/// Thread-safe cancellation and pause/resume controller shared between UI/CLI and transfer workers.
#[derive(Clone, Default)]
pub struct TransferControl {
    cancelled: Arc<AtomicBool>,
    pause_state: Arc<(Mutex<bool>, Condvar)>,
}

impl TransferControl {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let (lock, cvar) = &*self.pause_state;
        if let Ok(mut paused) = lock.lock() {
            *paused = false;
            cvar.notify_all();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn set_paused(&self, paused: bool) {
        let (lock, cvar) = &*self.pause_state;
        if let Ok(mut guard) = lock.lock() {
            *guard = paused;
            if !paused {
                cvar.notify_all();
            }
        }
    }

    pub fn is_paused(&self) -> bool {
        let (lock, _) = &*self.pause_state;
        lock.lock().map(|g| *g).unwrap_or(false)
    }

    /// Blocks cleanly with zero CPU burn while paused. Returns elapsed pause duration,
    /// or `Err(RustBridgeError::Cancelled)` if cancelled while paused.
    pub fn wait_if_paused(&self) -> Result<Duration> {
        if self.is_cancelled() {
            return Err(RustBridgeError::Cancelled);
        }
        let (lock, cvar) = &*self.pause_state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !*guard {
            return Ok(Duration::ZERO);
        }
        let pause_start = Instant::now();
        while *guard && !self.is_cancelled() {
            guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        if self.is_cancelled() {
            return Err(RustBridgeError::Cancelled);
        }
        Ok(pause_start.elapsed())
    }
}

#[derive(Debug, Clone)]
pub struct TransferProgress {
    pub current_filename: String,
    pub current_file_index: usize,
    pub total_files: usize,
    pub bytes_current_file: u64,
    pub total_bytes_current_file: u64,
    pub bytes_overall: u64,
    pub total_bytes_overall: u64,
    pub speed_mb_s: f64,
    pub eta_seconds: u64,
    pub paused: bool,
}

#[derive(Debug, Clone)]
pub struct TransferFileResult {
    pub remote_path: String,
    pub local_path: PathBuf,
    pub bytes_written: u64,
    pub sha256_hex: Option<String>,
    pub skipped: bool,
}

#[derive(Debug, Clone)]
pub struct BatchTransferResult {
    pub files: Vec<TransferFileResult>,
    pub total_bytes: u64,
    pub skipped_count: usize,
}

/// RAII guard that removes a `.part` temporary file on any early return or failure.
struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Sanitizes an untrusted remote filename so it cannot escape the target directory,
/// while preserving valid Unicode characters (Arabic, CJK, accents, emoji, spaces).
pub fn sanitize_filename(raw: &str) -> Result<String> {
    let trimmed = raw.trim_matches(|c| c == '/' || c == '\\');
    let candidate = trimmed.rsplit(['/', '\\']).next().unwrap_or("").trim();

    if candidate.is_empty() || candidate == "." || candidate == ".." {
        return Err(RustBridgeError::InvalidPath {
            path: raw.to_string(),
            reason: "filename is empty or refers to '.' / '..'".to_string(),
        });
    }

    let cleaned: String = candidate
        .chars()
        .map(|c| match c {
            '/' | '\\' | '\0' => '_',
            other => other,
        })
        .collect();

    if cleaned == "." || cleaned == ".." || cleaned.is_empty() {
        return Err(RustBridgeError::InvalidPath {
            path: raw.to_string(),
            reason: "sanitized filename is invalid".to_string(),
        });
    }

    Ok(cleaned)
}

/// Resolves the final output path in `target_dir` according to `policy`.
/// Returns `Ok(None)` when `ConflictPolicy::Skip` applies and the file already exists.
pub fn resolve_destination_path(
    target_dir: &Path,
    raw_filename: &str,
    policy: ConflictPolicy,
) -> Result<Option<PathBuf>> {
    let clean_name = sanitize_filename(raw_filename)?;
    let initial = target_dir.join(&clean_name);

    if !initial.exists() {
        return Ok(Some(initial));
    }

    match policy {
        ConflictPolicy::Overwrite => Ok(Some(initial)),
        ConflictPolicy::Skip => Ok(None),
        ConflictPolicy::AutoRename => {
            let (stem, ext) = split_stem_ext(&clean_name);
            for counter in 1u32..=100_000 {
                let candidate_name = match ext {
                    Some(e) => format!("{stem} ({counter}).{e}"),
                    None => format!("{stem} ({counter})"),
                };
                let candidate = target_dir.join(candidate_name);
                if !candidate.exists() {
                    return Ok(Some(candidate));
                }
            }
            Err(RustBridgeError::InvalidPath {
                path: initial.display().to_string(),
                reason: "too many duplicate filename collisions in destination folder".to_string(),
            })
        }
    }
}

fn split_stem_ext(filename: &str) -> (&str, Option<&str>) {
    // Keep leading dotfiles like ".env" intact without treating them as an empty stem
    if let Some(dot_idx) = filename.rfind('.') {
        if dot_idx > 0 && dot_idx + 1 < filename.len() {
            return (&filename[..dot_idx], Some(&filename[dot_idx + 1..]));
        }
    }
    (filename, None)
}

fn create_unique_temp_file(parent_dir: &Path) -> Result<(File, TempFileGuard)> {
    let pid = std::process::id();
    for _ in 0..1000 {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_name = format!(".rustbridge.{pid}.{seq}.part");
        let temp_path = parent_dir.join(temp_name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
        {
            Ok(file) => return Ok((file, TempFileGuard::new(temp_path))),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(RustBridgeError::from_fs_io(
                    temp_path,
                    "creating temporary transfer file",
                    e,
                ));
            }
        }
    }
    Err(RustBridgeError::InvalidPath {
        path: parent_dir.display().to_string(),
        reason: "could not allocate unique temporary file name".to_string(),
    })
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let file = File::open(path).map_err(|e| {
        RustBridgeError::from_fs_io(path, "opening file for checksum verification", e)
    })?;
    let mut reader = BufReader::with_capacity(256 * 1024, file);
    let mut ctx = Context::new(&SHA256);
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf).map_err(|e| {
            RustBridgeError::from_fs_io(path, "reading file for checksum verification", e)
        })?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    Ok(hex_encode(ctx.finish().as_ref()))
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Streams a single remote file over an open `AfcClient` into an explicit local destination path
/// using atomic temp-file + flush + fsync + rename semantics.
///
/// Guarantees:
/// - On error, cable disconnect, ENOSPC, or cancellation, the temporary `.part` file is deleted
///   and the final destination path is never left half-written.
/// - Verifies exact byte count against the remote file's `st_size` (when known).
/// - When `options.verify_checksum` is true, computes a streaming SHA-256 during download and
///   verifies the flushed temp file on disk matches before atomic rename.
#[allow(clippy::too_many_arguments)]
pub fn download_file_to_path<F>(
    client: &mut AfcClient,
    remote_path: &str,
    expected_size: Option<u64>,
    dest_path: &Path,
    options: &TransferOptions,
    control: &TransferControl,
    mut on_chunk: F,
) -> Result<TransferFileResult>
where
    F: FnMut(u64, u64),
{
    if control.is_cancelled() {
        return Err(RustBridgeError::Cancelled);
    }

    let expected_size = match expected_size {
        Some(sz) => Some(sz),
        None => match client.stat_entry(remote_path) {
            Ok(stat) => {
                if stat.is_dir {
                    return Err(RustBridgeError::InvalidPath {
                        path: remote_path.to_string(),
                        reason: "remote path is a directory, not a file".to_string(),
                    });
                }
                Some(stat.size)
            }
            Err(e) if e.is_disconnect() => return Err(e),
            Err(e) => return Err(e),
        },
    };

    let parent_dir = dest_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    fs::create_dir_all(parent_dir).map_err(|e| {
        RustBridgeError::from_fs_io(parent_dir, "creating destination directory", e)
    })?;

    if dest_path.exists() && options.conflict_policy == ConflictPolicy::Skip {
        return Ok(TransferFileResult {
            remote_path: remote_path.to_string(),
            local_path: dest_path.to_path_buf(),
            bytes_written: expected_size.unwrap_or(0),
            sha256_hex: None,
            skipped: true,
        });
    }

    let handle = client.open_file(remote_path, AFC_FOPEN_RDONLY)?;
    let (temp_file, mut temp_guard) = match create_unique_temp_file(parent_dir) {
        Ok(pair) => pair,
        Err(e) => {
            let _ = client.close_file(handle);
            return Err(e);
        }
    };

    let mut writer = BufWriter::with_capacity(WRITE_BUF_CAPACITY, temp_file);
    let mut hasher = options.verify_checksum.then(|| Context::new(&SHA256));
    let chunk_size = options.chunk_size.max(4096);
    let mut bytes_written = 0u64;

    let transfer_result: Result<()> = (|| {
        loop {
            control.wait_if_paused()?;

            let to_read = match expected_size {
                Some(exp) if bytes_written < exp => std::cmp::min(chunk_size, exp - bytes_written),
                Some(_) => chunk_size, // Read once more to confirm EOF (or detect file growth)
                None => chunk_size,
            };

            let chunk = client.read_chunk(handle, to_read)?;
            if chunk.is_empty() {
                break;
            }

            writer.write_all(&chunk).map_err(|e| {
                RustBridgeError::from_fs_io(temp_guard.path(), "writing transferred chunk", e)
            })?;

            if let Some(ref mut h) = hasher {
                h.update(&chunk);
            }

            bytes_written = bytes_written.saturating_add(chunk.len() as u64);
            on_chunk(chunk.len() as u64, bytes_written);
        }

        writer.flush().map_err(|e| {
            RustBridgeError::from_fs_io(temp_guard.path(), "flushing temporary file", e)
        })?;

        let inner_file = writer.into_inner().map_err(|e| {
            RustBridgeError::from_fs_io(
                temp_guard.path(),
                "finalizing buffered writer",
                e.into_error(),
            )
        })?;

        inner_file.sync_all().map_err(|e| {
            RustBridgeError::from_fs_io(temp_guard.path(), "syncing temporary file to disk", e)
        })?;

        if let Some(expected) = expected_size {
            if bytes_written != expected {
                return Err(RustBridgeError::IntegrityMismatch {
                    path: remote_path.to_string(),
                    expected_bytes: expected,
                    actual_bytes: bytes_written,
                });
            }
        }

        Ok(())
    })();

    let _ = client.close_file(handle);
    transfer_result?;

    let sha256_hex = if let Some(h) = hasher {
        let streamed_hex = hex_encode(h.finish().as_ref());
        let disk_hex = sha256_file(temp_guard.path())?;
        if disk_hex != streamed_hex {
            return Err(RustBridgeError::ChecksumMismatch {
                path: remote_path.to_string(),
                expected: streamed_hex,
                actual: disk_hex,
            });
        }
        Some(streamed_hex)
    } else {
        None
    };

    fs::rename(temp_guard.path(), dest_path).map_err(|e| {
        RustBridgeError::from_fs_io(dest_path, "atomically committing downloaded file", e)
    })?;
    temp_guard.disarm();

    Ok(TransferFileResult {
        remote_path: remote_path.to_string(),
        local_path: dest_path.to_path_buf(),
        bytes_written,
        sha256_hex,
        skipped: false,
    })
}

/// Downloads a batch of AFC/HouseArrest files into `target_dir` with progress callbacks,
/// atomic writes, conflict resolution, and pause/cancel support.
pub fn download_batch<F>(
    session: &ActiveSession,
    files: &[AfcFileInfo],
    default_app_id: Option<&str>,
    target_dir: &Path,
    options: &TransferOptions,
    control: &TransferControl,
    mut on_progress: F,
) -> Result<BatchTransferResult>
where
    F: FnMut(TransferProgress),
{
    if files.is_empty() {
        return Ok(BatchTransferResult {
            files: Vec::new(),
            total_bytes: 0,
            skipped_count: 0,
        });
    }

    fs::create_dir_all(target_dir)
        .map_err(|e| RustBridgeError::from_fs_io(target_dir, "creating destination folder", e))?;

    let total_files = files.len();
    let total_bytes_overall: u64 = files.iter().map(|f| f.size).sum();
    let mut bytes_overall_done = 0u64;
    let start_time = Instant::now();
    let mut total_paused = Duration::ZERO;
    let mut last_emit = Instant::now() - Duration::from_millis(200);

    let mut current_client: Option<AfcClient> = None;
    let mut current_service_key: Option<Option<String>> = None;
    let mut results = Vec::with_capacity(total_files);
    let mut skipped_count = 0usize;

    for (idx, entry) in files.iter().enumerate() {
        total_paused += control.wait_if_paused()?;

        let dest_opt = resolve_destination_path(target_dir, &entry.name, options.conflict_policy)?;
        let Some(dest_path) = dest_opt else {
            skipped_count += 1;
            bytes_overall_done = bytes_overall_done.saturating_add(entry.size);
            results.push(TransferFileResult {
                remote_path: entry.path.clone(),
                local_path: target_dir.join(sanitize_filename(&entry.name)?),
                bytes_written: entry.size,
                sha256_hex: None,
                skipped: true,
            });
            continue;
        };

        let needed_key = entry
            .app_id
            .clone()
            .or_else(|| default_app_id.map(ToString::to_string));

        if current_client.is_none() || current_service_key.as_ref() != Some(&needed_key) {
            let new_client = match &needed_key {
                Some(app_id) => session.open_app_house_arrest(app_id)?,
                None => session.open_afc()?,
            };
            current_client = Some(new_client);
            current_service_key = Some(needed_key);
        }

        let Some(client) = current_client.as_mut() else {
            return Err(RustBridgeError::DeviceDisconnected {
                detail: "AFC client unavailable".to_string(),
            });
        };

        // Emit start of file immediately so UI always shows current filename
        on_progress(build_progress(
            &entry.name,
            idx + 1,
            total_files,
            0,
            entry.size,
            bytes_overall_done,
            total_bytes_overall,
            start_time,
            total_paused,
            control.is_paused(),
        ));

        let file_res = download_file_to_path(
            client,
            &entry.path,
            Some(entry.size),
            &dest_path,
            options,
            control,
            |delta, file_done| {
                bytes_overall_done = bytes_overall_done.saturating_add(delta);
                if last_emit.elapsed().as_millis() >= PROGRESS_INTERVAL_MS
                    || file_done >= entry.size
                {
                    on_progress(build_progress(
                        &entry.name,
                        idx + 1,
                        total_files,
                        file_done,
                        entry.size,
                        bytes_overall_done,
                        total_bytes_overall,
                        start_time,
                        total_paused,
                        control.is_paused(),
                    ));
                    last_emit = Instant::now();
                }
            },
        )?;

        results.push(file_res);
    }

    Ok(BatchTransferResult {
        files: results,
        total_bytes: bytes_overall_done,
        skipped_count,
    })
}

#[allow(clippy::too_many_arguments)]
fn build_progress(
    filename: &str,
    current_file_index: usize,
    total_files: usize,
    bytes_current_file: u64,
    total_bytes_current_file: u64,
    bytes_overall: u64,
    total_bytes_overall: u64,
    start_time: Instant,
    total_paused: Duration,
    paused: bool,
) -> TransferProgress {
    let active_secs = start_time
        .elapsed()
        .saturating_sub(total_paused)
        .as_secs_f64();
    let speed_mb_s = if active_secs > 0.05 {
        (bytes_overall as f64) / (1024.0 * 1024.0 * active_secs)
    } else {
        0.0
    };
    let rem_bytes = total_bytes_overall.saturating_sub(bytes_overall);
    let eta_seconds = if speed_mb_s > 0.05 {
        (rem_bytes as f64 / (speed_mb_s * 1024.0 * 1024.0)) as u64
    } else {
        0
    };

    TransferProgress {
        current_filename: filename.to_string(),
        current_file_index,
        total_files,
        bytes_current_file,
        total_bytes_current_file,
        bytes_overall,
        total_bytes_overall,
        speed_mb_s,
        eta_seconds,
        paused,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn sanitize_filename_preserves_unicode_and_blocks_traversal() {
        assert_eq!(sanitize_filename("IMG_001.HEIC").unwrap(), "IMG_001.HEIC");
        assert_eq!(
            sanitize_filename("صورة_القاهرة_🌅.heic").unwrap(),
            "صورة_القاهرة_🌅.heic"
        );
        assert_eq!(
            sanitize_filename("日本語ファイル.mov").unwrap(),
            "日本語ファイル.mov"
        );
        assert_eq!(
            sanitize_filename("/DCIM/100APPLE/café résumé.pdf").unwrap(),
            "café résumé.pdf"
        );
        assert_eq!(sanitize_filename("../../etc/passwd").unwrap(), "passwd");
        assert!(sanitize_filename("..").is_err());
        assert!(sanitize_filename(".").is_err());
        assert!(sanitize_filename("/").is_err());
        assert!(sanitize_filename("").is_err());
    }

    #[test]
    fn conflict_policy_auto_rename_and_skip() {
        let dir = tempdir().unwrap();
        let existing = dir.path().join("report.pdf");
        fs::write(&existing, b"first").unwrap();

        let renamed =
            resolve_destination_path(dir.path(), "report.pdf", ConflictPolicy::AutoRename)
                .unwrap()
                .unwrap();
        assert_eq!(renamed, dir.path().join("report (1).pdf"));

        fs::write(&renamed, b"second").unwrap();
        let renamed2 =
            resolve_destination_path(dir.path(), "report.pdf", ConflictPolicy::AutoRename)
                .unwrap()
                .unwrap();
        assert_eq!(renamed2, dir.path().join("report (2).pdf"));

        assert_eq!(
            resolve_destination_path(dir.path(), "report.pdf", ConflictPolicy::Skip).unwrap(),
            None
        );
        assert_eq!(
            resolve_destination_path(dir.path(), "report.pdf", ConflictPolicy::Overwrite)
                .unwrap()
                .unwrap(),
            existing
        );
    }

    #[test]
    fn temp_guard_cleans_up_on_drop() {
        let dir = tempdir().unwrap();
        let (file, guard) = create_unique_temp_file(dir.path()).unwrap();
        let path = guard.path().to_path_buf();
        drop(file);
        assert!(path.exists());
        drop(guard);
        assert!(!path.exists());
    }
}
