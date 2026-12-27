//! The app's own copy of uv, for a machine with neither uv nor a Python the
//! app can use. It is fetched from one pinned release, checked against a
//! pinned SHA-256, and everything it downloads stays under one folder:
//!
//! - `bin-<sum>/uv`: the program; it is there only once its sum has matched;
//! - `python/`: the Python it brings;
//! - `cache/`: its package cache, removed after an install;
//! - `download.part`: a download under way.

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

use super::env::{EnvEvent, EnvStep, InstallError};

/// A download that sends nothing for this long has failed.
const STALL: Duration = Duration::from_secs(60);

/// uv 0.14.0's wheels on PyPI, by architecture: address and SHA-256.
pub const RELEASES: [(&str, &str, &str); 2] = [
    (
        "x86_64",
        "https://files.pythonhosted.org/packages/82/2e/71128f4d8235d7d82560f0c9ab305f26880a2122e4402f464dff7aae14f1/uv-0.14.0-py3-none-manylinux2014_x86_64.manylinux_2_17_x86_64.whl",
        "db600d1278ae358b79cad74f956e1e147a9d234303dbf67c2749bb9f0446bb66",
    ),
    (
        "aarch64",
        "https://files.pythonhosted.org/packages/c3/9c/539451da25a0501c0512317f41678d73a97601e29693ea0737a4b3967c24/uv-0.14.0-py3-none-manylinux2014_aarch64.manylinux_2_17_aarch64.musllinux_1_1_aarch64.whl",
        "8e0f49f43a6b8dffa1101e53543e751f8ef2b89e2554b820dfd556bc4a4ae3c3",
    ),
];

/// Debug builds only: `"<address> <sha256>"` fetches from there instead, for
/// trying the install against a local server.
#[cfg(debug_assertions)]
const SOURCE_ENV: &str = "CAD_STUDIO_UV_SOURCE";

/// Where the app's own uv comes from and where it lives.
#[derive(Debug, Clone)]
pub struct OwnUv {
    pub home: PathBuf,
    pub url: String,
    pub sha256: String,
}

impl OwnUv {
    /// The pinned release for this machine, under the app's data folder.
    /// `None` on an architecture without one, and in tests, which never
    /// reach the network.
    pub fn pinned() -> Option<OwnUv> {
        let home = crate::storage::data_dir().join("uv");
        #[cfg(debug_assertions)]
        if let Ok(source) = std::env::var(SOURCE_ENV) {
            let (url, sha256) = source.split_once(' ')?;
            return Some(OwnUv {
                home,
                url: url.to_string(),
                sha256: sha256.to_string(),
            });
        }
        if crate::agent::guard::active() {
            return None;
        }
        let (_, url, sha256) = RELEASES
            .iter()
            .find(|(arch, ..)| *arch == std::env::consts::ARCH)?;
        Some(OwnUv {
            home,
            url: (*url).to_string(),
            sha256: (*sha256).to_string(),
        })
    }

    /// The program, one folder for each release.
    pub fn program(&self) -> PathBuf {
        let sum = self.sha256.get(..12).unwrap_or(&self.sha256);
        self.home.join(format!("bin-{sum}")).join("uv")
    }

    /// What keeps this uv, its Python and its cache in the app's folder,
    /// whatever the user's own uv settings say.
    pub fn env(&self) -> Vec<(String, String)> {
        let folder = |name: &str| self.home.join(name).to_string_lossy().into_owned();
        [
            ("UV_PYTHON_INSTALL_DIR", folder("python")),
            ("UV_CACHE_DIR", folder("cache")),
            ("UV_PYTHON_DOWNLOADS", "automatic".to_string()),
            ("UV_PYTHON_PREFERENCE", "managed".to_string()),
            ("UV_PYTHON_INSTALL_BIN", "0".to_string()),
            ("UV_NO_CONFIG", "1".to_string()),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect()
    }

    /// Removes the package cache; the environment keeps its own files.
    pub fn clear_cache(&self) {
        let _ = fs::remove_dir_all(self.home.join("cache"));
    }

    /// Removes what was downloaded, the program too: a reinstall starts
    /// clean.
    pub fn clear_downloads(&self) {
        self.clear_cache();
        let _ = fs::remove_dir_all(self.home.join("python"));
        for entry in fs::read_dir(&self.home).into_iter().flatten().flatten() {
            if entry.file_name().to_string_lossy().starts_with("bin-") {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }

    fn partial(&self) -> PathBuf {
        self.home.join("download.part")
    }

    /// Removes what a download that was stopped left.
    pub(super) fn clear_partial(&self) {
        let _ = fs::remove_file(self.partial());
    }

    /// Downloads, checks and unpacks the program. A failure leaves no partial
    /// file, and so does a caller that stops listening. `progress` runs from
    /// `from` to `to` with the bytes received.
    pub(super) async fn fetch(
        &self,
        events: &mpsc::Sender<EnvEvent>,
        (from, to): (f64, f64),
        seen: &AtomicU64,
    ) -> Result<(), InstallError> {
        fs::create_dir_all(&self.home).map_err(save_error)?;
        let part = self.partial();
        let result = match self.download(&part, events, (from, to), seen).await {
            Ok(()) => self.unpack(&part),
            Err(error) => Err(error),
        };
        let _ = fs::remove_file(&part);
        result
    }

    async fn download(
        &self,
        part: &Path,
        events: &mpsc::Sender<EnvEvent>,
        (from, to): (f64, f64),
        seen: &AtomicU64,
    ) -> Result<(), InstallError> {
        let failed = |detail: String| InstallError::DownloadFailed { detail };
        let mut file = fs::File::create(part).map_err(save_error)?;
        let mut hash = Sha256::new();
        let mut chunks = receive(self.url.clone());
        let (mut total, mut received) = (None, 0u64);
        loop {
            let next = tokio::select! {
                next = tokio::time::timeout(STALL, chunks.recv()) => next,
                () = events.closed() => return Err(failed("canceled".to_string())),
            };
            match next {
                Err(_) => return Err(failed("no data for a minute".to_string())),
                Ok(None) => return Err(failed("the download stopped".to_string())),
                Ok(Some(Err(detail))) => return Err(failed(detail)),
                Ok(Some(Ok(Chunk::Length(length)))) => total = length,
                Ok(Some(Ok(Chunk::Data(bytes)))) => {
                    file.write_all(&bytes).map_err(save_error)?;
                    hash.update(&bytes);
                    received += bytes.len() as u64;
                    seen.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                    if let Some(total) = total.filter(|total| *total > 0) {
                        let done = (received as f64 / total as f64).min(1.0);
                        let _ = events.try_send(EnvEvent::Progress {
                            value: from + (to - from) * done,
                            step: EnvStep::DownloadingInstaller,
                        });
                        let _ = events.try_send(EnvEvent::Received {
                            bytes: received,
                            total,
                        });
                    }
                }
                Ok(Some(Ok(Chunk::End))) => break,
            }
        }
        let sum: String = hash
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if sum != self.sha256 {
            return Err(InstallError::DownloadMismatch);
        }
        Ok(())
    }

    /// Takes the program out of the wheel. It appears under its final name
    /// only when complete.
    fn unpack(&self, wheel: &Path) -> Result<(), InstallError> {
        let damaged = |error: zip::result::ZipError| InstallError::DownloadFailed {
            detail: error.to_string(),
        };
        let mut archive =
            zip::ZipArchive::new(fs::File::open(wheel).map_err(save_error)?).map_err(damaged)?;
        let name = archive
            .file_names()
            .find(|name| name.ends_with(".data/scripts/uv"))
            .map(str::to_string)
            .ok_or_else(|| InstallError::DownloadFailed {
                detail: "the download has no uv program".to_string(),
            })?;
        let mut entry = archive.by_name(&name).map_err(damaged)?;
        let program = self.program();
        let folder = program.parent().unwrap_or(&self.home);
        fs::create_dir_all(folder).map_err(save_error)?;
        let part = folder.join("uv.part");
        let written = (|| {
            io::copy(&mut entry, &mut fs::File::create(&part)?)?;
            fs::set_permissions(&part, fs::Permissions::from_mode(0o755))?;
            fs::File::open(&part)?.sync_all()?;
            fs::rename(&part, &program)
        })();
        if let Err(error) = written {
            let _ = fs::remove_file(&part);
            return Err(save_error(error));
        }
        self.remove_older(folder);
        Ok(())
    }

    /// Drops the programs of earlier pins.
    fn remove_older(&self, keep: &Path) {
        for entry in fs::read_dir(&self.home).into_iter().flatten().flatten() {
            if entry.file_name().to_string_lossy().starts_with("bin-") && entry.path() != keep {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }
}

fn save_error(error: io::Error) -> InstallError {
    match error.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => InstallError::DiskFull,
        _ => InstallError::SaveFailed {
            error: error.to_string(),
        },
    }
}

enum Chunk {
    Length(Option<u64>),
    Data(Vec<u8>),
    End,
}

/// Reads `url` on a thread of its own, so that a stalled connection holds up
/// neither the install nor quitting the app. Dropping the receiver ends it at
/// its next chunk. An `https` address is never left for plain `http`.
fn receive(url: String) -> mpsc::Receiver<Result<Chunk, String>> {
    let (sender, chunks) = mpsc::channel(16);
    std::thread::spawn(move || {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .https_only(url.starts_with("https:"))
            .timeout_connect(Some(STALL))
            .timeout_recv_response(Some(STALL))
            .build()
            .into();
        let response = match agent.get(&url).call() {
            Ok(response) => response,
            Err(error) => {
                let _ = sender.blocking_send(Err(error.to_string()));
                return;
            }
        };
        let body = response.into_body();
        if sender
            .blocking_send(Ok(Chunk::Length(body.content_length())))
            .is_err()
        {
            return;
        }
        let mut reader = body.into_reader();
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let chunk = match reader.read(&mut buffer) {
                Ok(0) => Ok(Chunk::End),
                Ok(read) => Ok(Chunk::Data(buffer[..read].to_vec())),
                Err(error) => Err(error.to_string()),
            };
            let last = !matches!(chunk, Ok(Chunk::Data(_)));
            if sender.blocking_send(chunk).is_err() || last {
                return;
            }
        }
    });
    chunks
}
