//! Auditable host-platform boundary for local IPC and owner-only storage.
//!
//! Uses owner-mode filesystem objects and Unix-domain sockets.

#![forbid(unsafe_code)]

#[cfg(not(unix))]
compile_error!("ArkForge local IPC supports Unix hosts only");

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalChannel {
    Public,
    Controller,
    Supervisor,
}

impl LocalChannel {
    fn name(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Controller => "controller",
            Self::Supervisor => "supervisor",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalEndpoint(PathBuf);

impl LocalEndpoint {
    pub fn for_runtime(runtime_dir: &Path, channel: LocalChannel) -> Self {
        Self(runtime_dir.join(format!("{}.sock", channel.name())))
    }

    pub fn display(&self) -> impl fmt::Display + '_ {
        self.0.display()
    }
}

pub struct LocalStream(UnixStream);

impl fmt::Debug for LocalStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalStream").finish_non_exhaustive()
    }
}

impl LocalStream {
    pub fn connect(endpoint: &LocalEndpoint) -> io::Result<Self> {
        UnixStream::connect(&endpoint.0).map(Self)
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        self.0.try_clone().map(Self)
    }

    /// Bounds how long a single read waits for the peer; `None` restores blocking wait.
    pub fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.0.set_read_timeout(timeout)
    }
}

impl Read for LocalStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.read(buffer)
    }
}

impl Write for LocalStream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.0.write(buffer)
    }

    fn write_vectored(&mut self, bufs: &[io::IoSlice<'_>]) -> io::Result<usize> {
        self.0.write_vectored(bufs)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

pub struct LocalListener(UnixListener);

impl fmt::Debug for LocalListener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalListener").finish_non_exhaustive()
    }
}

impl LocalListener {
    pub fn bind(endpoint: &LocalEndpoint) -> io::Result<Self> {
        let _ = fs::remove_file(&endpoint.0);
        let listener = UnixListener::bind(&endpoint.0)?;
        protect_path(&endpoint.0, false)?;
        Ok(Self(listener))
    }

    pub fn set_nonblocking(&mut self, nonblocking: bool) -> io::Result<()> {
        self.0.set_nonblocking(nonblocking)
    }

    pub fn accept(&mut self) -> io::Result<LocalStream> {
        let (stream, _) = self.0.accept()?;
        // BSD/macOS may inherit O_NONBLOCK from a polling listener.
        stream.set_nonblocking(false)?;
        Ok(LocalStream(stream))
    }
}

/// Applies an owner-only access boundary to an existing filesystem object.
pub fn protect_path(path: &Path, directory: bool) -> io::Result<()> {
    fs::set_permissions(
        path,
        fs::Permissions::from_mode(if directory { 0o700 } else { 0o600 }),
    )
}

/// Creates a directory (and parents) and applies owner-only permissions (0700).
pub fn ensure_owner_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    protect_path(path, true)
}

/// Creates a new owner-only (0600) file exclusively, writes `bytes`, and fsyncs file + parent dir.
pub fn create_new_owner_only(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    let write_res = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        protect_path(path, false)
    })();
    if let Err(err) = write_res {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(err);
    }
    if let Some(parent) = path.parent() {
        sync_directory(parent)?;
    }
    Ok(())
}

/// Atomically writes `bytes` to `path` via a sibling owner-only (0600) temp file, fsyncing both
/// file and parent directory.
pub fn atomic_write_owner_only(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("atomic write path has no parent directory"))?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("tmp");
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp = parent.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let write_res = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        protect_path(&temp, false)?;
        drop(file);
        replace_file(&temp, path)?;
        sync_directory(parent)
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&temp);
        return Err(err);
    }
    Ok(())
}

/// Fills bytes from the operating system CSPRNG.
pub fn fill_random(bytes: &mut [u8]) -> io::Result<()> {
    fs::File::open("/dev/urandom")?.read_exact(bytes)
}

/// Flushes directory metadata to durable storage.
pub fn sync_directory(path: &Path) -> io::Result<()> {
    fs::File::open(path)?.sync_all()
}

/// Atomically publishes a same-volume temporary file, replacing an older target.
pub fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
    fs::rename(source, target)
}

/// Returns bytes available to the current caller on the volume containing an existing path.
pub fn volume_available_bytes(path: &Path) -> io::Result<u64> {
    let output = std::process::Command::new("df")
        .arg("-Pk")
        .arg(path)
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other("df reported a failure"));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text
        .lines()
        .nth(1)
        .ok_or_else(|| io::Error::other("df produced no data line"))?;
    let available_kb: u64 = line
        .split_whitespace()
        .nth(3)
        .and_then(|field| field.parse().ok())
        .ok_or_else(|| io::Error::other("df data line has no available column"))?;
    Ok(available_kb.saturating_mul(1024))
}

/// The legacy filesystem name used only on Unix for stale-socket cleanup.
pub fn unix_socket_path(runtime_dir: &Path, channel: LocalChannel) -> Option<PathBuf> {
    Some(runtime_dir.join(format!("{}.sock", channel.name())))
}
