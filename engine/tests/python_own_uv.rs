//! The install on a machine with neither uv nor a usable Python: the app
//! fetches its own uv. A local server stands for the download site and a
//! shell script for uv.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use engine::python::env::{self, EnvEvent, EnvFailure, EnvLog, EnvStep, InstallError};
use engine::python::uv::{OwnUv, RELEASES};
use sha2::{Digest, Sha256};

/// Installs write the process-global versions line, and write programs they
/// then run; one at a time.
static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> std::sync::MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// What acts like uv: `venv --python 3.12 DIR` and `pip install`.
const FAKE_UV: &str = r#"#!/bin/sh
case "$1" in
venv)
    mkdir -p "$4/bin" "$UV_PYTHON_INSTALL_DIR" "$UV_CACHE_DIR"
    : > "$UV_PYTHON_INSTALL_DIR/interpreter"
    : > "$UV_CACHE_DIR/package"
    echo "downloads=$UV_PYTHON_DOWNLOADS no_config=$UV_NO_CONFIG bin=$UV_PYTHON_INSTALL_BIN"
    printf '#!/bin/sh\nprintf "0.8.1\\nPython 3.12.4, build123d 0.8.1\\n"\n' > "$4/bin/python"
    chmod +x "$4/bin/python"
    ;;
pip) echo installed ;;
esac
"#;

fn wheel() -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    // the same bytes every time
    let stored = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .last_modified_time(zip::DateTime::default());
    zip.start_file("uv-9.9.9.data/scripts/uv", stored).unwrap();
    zip.write_all(FAKE_UV.as_bytes()).unwrap();
    // room for a connection to be lost partway
    zip.start_file("uv-9.9.9.dist-info/RECORD", stored).unwrap();
    zip.write_all(&vec![b'x'; 400_000]).unwrap();
    zip.finish().unwrap().into_inner()
}

fn sum(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[derive(Clone, Copy)]
enum Serve {
    All,
    /// Half the body, then the connection closes.
    Cut,
}

fn serve(body: Vec<u8>, how: Serve) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/uv.whl", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&hits);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            seen.fetch_add(1, Ordering::SeqCst);
            let body = body.clone();
            std::thread::spawn(move || {
                let _ = stream.read(&mut [0; 4096]);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let part = match how {
                    Serve::All => body.len(),
                    _ => body.len() / 2,
                };
                let _ = stream.write_all(&body[..part]);
                let _ = stream.flush();
            });
        }
    });
    (url, hits)
}

struct Machine {
    root: tempfile::TempDir,
    own: OwnUv,
}

impl Machine {
    fn new(url: String, sha256: String) -> Machine {
        let root = tempfile::tempdir().unwrap();
        let own = OwnUv {
            home: root.path().join("uv"),
            url,
            sha256,
        };
        Machine { root, own }
    }

    fn venv(&self) -> PathBuf {
        self.root.path().join("venv")
    }

    fn part(&self) -> PathBuf {
        self.own.home.join("download.part")
    }

    fn install(&self, probe: &env::Probe) -> env::EnvHandle {
        env::install(
            &self.venv(),
            &env::streaming_spawn(),
            probe,
            Some(&self.own),
        )
    }
}

/// Neither uv nor any Python answers.
fn bare() -> env::Probe {
    Arc::new(|_, _| None)
}

async fn drain(mut handle: env::EnvHandle) -> Vec<EnvEvent> {
    let mut events = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_secs(20), handle.events.recv()).await
    {
        let done = matches!(event, EnvEvent::Finished(_));
        events.push(event);
        if done {
            break;
        }
    }
    events
}

fn ready(events: &[EnvEvent]) -> bool {
    matches!(events.last(), Some(EnvEvent::Finished(Ok(_))))
}

fn error(events: &[EnvEvent]) -> InstallError {
    match events.last() {
        Some(EnvEvent::Finished(Err(EnvFailure::InstallFailed(error)))) => error.clone(),
        other => panic!("expected a failed install, got {other:?}"),
    }
}

fn logged(events: &[EnvEvent], needle: &str) -> bool {
    events
        .iter()
        .any(|e| matches!(e, EnvEvent::Log(EnvLog::Text(line)) if line.contains(needle)))
}

fn assert_nothing_left(machine: &Machine) {
    assert!(!machine.own.program().exists(), "a program was left");
    assert!(
        std::fs::symlink_metadata(machine.part()).is_err(),
        "a partial download was left"
    );
}

#[tokio::test]
async fn neither_uv_nor_python_fetches_uv_into_the_app_folder() {
    let _lock = lock();
    let (url, hits) = serve(wheel(), Serve::All);
    let machine = Machine::new(url, sum(&wheel()));
    let events = drain(machine.install(&bare())).await;
    assert!(ready(&events), "{events:?}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(machine.own.program().starts_with(&machine.own.home));
    assert!(machine.own.program().exists());
    assert!(!machine.part().exists());
    assert!(machine.own.home.join("python/interpreter").exists());
    assert!(!machine.own.home.join("cache").exists());
    assert!(logged(&events, "downloads=automatic no_config=1 bin=0"));
    assert!(events.iter().any(|e| matches!(e,
        EnvEvent::Progress { value, step: EnvStep::DownloadingInstaller } if *value > 0.09 && *value <= 0.1)));
    let size = wheel().len() as u64;
    assert!(events.iter().any(|e| matches!(e,
        EnvEvent::Received { bytes, total } if *total == size && *bytes <= size)));

    // the next install has it already
    let events = drain(machine.install(&bare())).await;
    assert!(ready(&events), "{events:?}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_wrong_sum_deletes_the_download() {
    let _lock = lock();
    let (url, _) = serve(wheel(), Serve::All);
    let machine = Machine::new(url, sum(b"something else"));
    let events = drain(machine.install(&bare())).await;
    assert_eq!(error(&events), InstallError::DownloadMismatch);
    assert_nothing_left(&machine);
    assert!(!machine.venv().exists());
}

#[tokio::test]
async fn a_lost_connection_leaves_nothing_and_the_next_try_works() {
    let _lock = lock();
    let (url, _) = serve(wheel(), Serve::Cut);
    let mut machine = Machine::new(url, sum(&wheel()));
    let events = drain(machine.install(&bare())).await;
    assert_eq!(error(&events), InstallError::ConnectionLost, "{events:?}");
    assert_nothing_left(&machine);

    machine.own.url = serve(wheel(), Serve::All).0;
    let events = drain(machine.install(&bare())).await;
    assert!(ready(&events), "{events:?}");
}

#[tokio::test]
async fn a_uv_on_the_machine_is_used_and_nothing_is_fetched() {
    let _lock = lock();
    let (url, hits) = serve(wheel(), Serve::All);
    let machine = Machine::new(url, sum(&wheel()));
    let probe: env::Probe =
        Arc::new(|program, _| (program.file_name()? == "uv").then(|| (0, "uv 0.5".into())));
    let argvs = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&argvs);
    let spawn: env::Spawn = Arc::new(move |argv, cwd, extra| {
        seen.lock().unwrap().push((argv.to_vec(), extra.to_vec()));
        engine::processes::spawn_streaming(&["/bin/false".to_string()], cwd, &[])
    });
    let events = drain(env::install(
        &machine.venv(),
        &spawn,
        &probe,
        Some(&machine.own),
    ))
    .await;
    assert_eq!(
        error(&events),
        InstallError::CommandFailed {
            command: "uv".into()
        }
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    let argvs = argvs.lock().unwrap();
    assert_ne!(Path::new(&argvs[0].0[0]), machine.own.program());
    assert!(argvs[0].1.is_empty());
}

#[test]
fn releases_are_pinned_for_both_architectures_over_https() {
    let arches: Vec<&str> = RELEASES.iter().map(|(arch, ..)| *arch).collect();
    assert_eq!(arches, ["x86_64", "aarch64"]);
    for (arch, url, sha256) in RELEASES {
        assert!(url.starts_with("https://files.pythonhosted.org/"));
        assert!(url.ends_with(".whl") && url.contains(arch), "{url}");
        assert!(sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit()));
    }
}

#[test]
fn a_test_is_never_given_the_real_download() {
    assert!(OwnUv::pinned().is_none());
}
