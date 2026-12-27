use super::*;
use std::fs;
use std::sync::OnceLock;
use tempfile::TempDir;

// Exercise the real command line, native format checks and OS process handles.
// Compile the tiny fixture once per test process, outside the package tree.
fn fake_binary() -> &'static [u8] {
    static BINARY: OnceLock<Vec<u8>> = OnceLock::new();
    BINARY.get_or_init(|| {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("server.rs");
        let output = dir
            .path()
            .join(format!("server{}", std::env::consts::EXE_SUFFIX));
        fs::write(&file, include_bytes!("../fixtures/server.rs")).unwrap();
        assert!(
            std::process::Command::new("rustc")
                .args(["--edition=2024", "-Cdebuginfo=0"])
                .arg(file)
                .arg("-o")
                .arg(&output)
                .status()
                .unwrap()
                .success()
        );
        fs::read(output).unwrap()
    })
}

struct Fixture {
    dir: TempDir,
    binary: PathBuf,
    model: PathBuf,
    runtime: Runtime,
    url: String,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let mut runtime = Runtime::new(root).unwrap();
        runtime.host = root.join("bin/interpreter");
        let resources = root.join("codex-resources/llama.cpp");
        fs::create_dir_all(&resources).unwrap();
        let binary = resources.join(format!("llama-server{}", std::env::consts::EXE_SUFFIX));
        fs::write(&binary, fake_binary()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let model = root.join("test model.gguf");
        fs::write(&model, b"GGUFfixture").unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        runtime
            .address
            .set_port(listener.local_addr().unwrap().port());
        runtime.timeout = Duration::from_secs(3);
        let url = format!("http://{}/v1", runtime.address);
        Self {
            dir,
            binary,
            model,
            runtime,
            url,
        }
    }

    fn input<'a>(&'a self, id: &'a str) -> VerifiedModel<'a> {
        VerifiedModel {
            id,
            path: &self.model,
            context_window: 4096,
        }
    }

    async fn acquire(&self, id: &str) -> Result<Lease, Error> {
        self.runtime
            .acquire(self.input(id), &self.url, &CancellationToken::new())
            .await
    }

    fn pid(&self) -> String {
        fs::read_to_string(self.model.with_extension("pid")).unwrap()
    }

    fn assert_free(&self) {
        TcpListener::bind(self.runtime.address).unwrap();
        File::options()
            .write(true)
            .open(self.dir.path().join("llama-server.lock"))
            .unwrap()
            .try_lock()
            .unwrap();
    }
}

#[tokio::test]
async fn reuse_preserve_switch_stream_and_shutdown() {
    let f = Fixture::new();
    let id = "test/Qwen-0.5B-GGUF:Q4_K_M";
    let lease = f.acquire(id).await.unwrap();
    let first = f.pid();
    let mut reply = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{}/chat/completions", f.url))
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .unwrap();
    let mut stream = Vec::new();
    while let Some(chunk) = reply.chunk().await.unwrap() {
        stream.extend_from_slice(&chunk);
    }
    let text = String::from_utf8(stream).unwrap();
    assert!(text.contains("\"content\":\"synthetic\"") && text.ends_with("data: [DONE]\n\n"));
    drop(lease);

    let bad = f.dir.path().join("sensitive-name");
    fs::write(&bad, b"bad!").unwrap();
    let error = f
        .runtime
        .acquire(
            VerifiedModel {
                path: &bad,
                ..f.input("another")
            },
            &f.url,
            &CancellationToken::new(),
        )
        .await
        .err()
        .unwrap();
    assert_eq!(error, Error::Model);
    assert!(!format!("{error:?} {error}").contains("sensitive-name"));
    drop(f.acquire(id).await.unwrap());
    assert_eq!(f.pid(), first);
    drop(f.acquire("another").await.unwrap());
    assert_ne!(f.pid(), first);
    f.runtime.shutdown().await.unwrap();
    f.runtime.shutdown().await.unwrap();
    assert_eq!(f.acquire("another").await.err(), Some(Error::Cancelled));
    f.assert_free();
}

#[tokio::test]
async fn reject_foreign_listener_without_contact_or_adoption() {
    let f = Fixture::new();
    let foreign = TcpListener::bind(f.runtime.address).unwrap();
    foreign.set_nonblocking(true).unwrap();
    assert_eq!(f.acquire("same").await.err(), Some(Error::Busy));
    f.runtime.shutdown().await.unwrap();
    assert_eq!(
        foreign.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(!f.model.with_extension("pid").exists());
    assert!(TcpListener::bind(f.runtime.address).is_err());
}

#[tokio::test]
async fn failed_startups_release_port_and_lock() {
    let mut f = Fixture::new();
    for (id, expected) in [
        ("wrong", Error::Identity),
        ("redirect", Error::Identity),
        ("oversized", Error::Identity),
        ("exit", Error::Child),
    ] {
        assert_eq!(f.acquire(id).await.err(), Some(expected));
        f.assert_free();
    }
    f.runtime.timeout = Duration::from_millis(350);
    for id in ["hang", "wrong-port", "loading"] {
        assert_eq!(f.acquire(id).await.err(), Some(Error::Timeout));
        f.assert_free();
    }
}

#[tokio::test]
async fn cancellation_and_shutdown_interrupt_startup() {
    for shutdown in [false, true] {
        let f = Fixture::new();
        let cancel = CancellationToken::new();
        let interrupt = async {
            while !f.model.with_extension("pid").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            if shutdown {
                f.runtime.shutdown().await.unwrap();
            } else {
                cancel.cancel();
            }
        };
        let (result, interrupted) = tokio::join!(
            f.runtime.acquire(f.input("hang"), &f.url, &cancel),
            tokio::time::timeout(Duration::from_secs(4), interrupt)
        );
        interrupted.unwrap();
        assert_eq!(result.err(), Some(Error::Cancelled));
        f.assert_free();
    }
}

#[tokio::test]
async fn competing_turns_and_managers_cannot_steal_a_lease() {
    let f = Fixture::new();
    let lease = f.acquire("first").await.unwrap();
    let pid = f.pid();
    let mut competing = Runtime::new(f.dir.path()).unwrap();
    competing.host = f.runtime.host.clone();
    competing.address = f.runtime.address;
    assert_eq!(
        competing
            .acquire(f.input("first"), &f.url, &CancellationToken::new())
            .await
            .err(),
        Some(Error::Busy)
    );
    let mut switch = Box::pin(f.acquire("second"));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut switch)
            .await
            .is_err()
    );
    assert_eq!(f.pid(), pid);
    drop(lease);
    drop(switch.await.unwrap());
    assert_ne!(f.pid(), pid);
    f.runtime.shutdown().await.unwrap();
    f.assert_free();
}

#[tokio::test]
async fn rejects_endpoint_overrides_and_invalid_resources() {
    let f = Fixture::new();
    for url in [
        "http://127.0.0.1:1/v1",
        "http://localhost:17654/v1",
        "https://example.invalid/v1",
    ] {
        assert_eq!(
            f.runtime
                .acquire(f.input("a"), url, &CancellationToken::new())
                .await
                .err(),
            Some(Error::Endpoint)
        );
    }
    assert_eq!(f.acquire("a,b").await.err(), Some(Error::Model));
    fs::write(&f.binary, [0; 64]).unwrap();
    assert_eq!(f.acquire("a").await.err(), Some(Error::Package));
    fs::remove_file(&f.binary).unwrap();
    assert_eq!(f.acquire("a").await.err(), Some(Error::Package));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(std::env::current_exe().unwrap(), &f.binary).unwrap();
        assert_eq!(f.acquire("a").await.err(), Some(Error::Package));
    }
    assert!(!f.model.with_extension("pid").exists());
}

#[tokio::test]
async fn matching_foreign_child_winning_bind_race_is_never_adopted_or_killed() {
    let f = Fixture::new();
    let race = async {
        while !f.model.with_extension("pid").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Command::new(&f.binary)
            .env_clear()
            .kill_on_drop(true)
            .args([
                "--model",
                "foreign",
                "--alias",
                "wrong-port",
                "--host",
                "127.0.0.1",
                "--port",
            ])
            .arg(f.runtime.address.port().to_string())
            .args(["--ctx-size", "4096", "--parallel", "1", "--jinja"])
            .current_dir(f.dir.path())
            .spawn()
            .unwrap()
    };
    let (result, foreign) = tokio::join!(
        f.acquire("wrong-port"),
        tokio::time::timeout(Duration::from_secs(4), race)
    );
    let mut foreign = foreign.unwrap();
    assert_eq!(result.err(), Some(Error::Busy));
    f.runtime.shutdown().await.unwrap();
    assert!(foreign.try_wait().unwrap().is_none());
    foreign.kill().await.unwrap();
    f.assert_free();
}

#[tokio::test]
async fn concurrent_cold_requests_share_one_child_and_shutdown_waits_for_release() {
    let f = Fixture::new();
    let turn = async {
        let _lease = f.acquire("same").await.unwrap();
        f.pid()
    };
    let (first, second) = tokio::join!(biased; turn, f.acquire("same"));
    let lease = second.unwrap();
    assert_eq!(first, f.pid());
    let mut shutdown = Box::pin(f.runtime.shutdown());
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut shutdown)
            .await
            .is_err()
    );
    drop(lease);
    shutdown.await.unwrap();
    f.assert_free();
}
