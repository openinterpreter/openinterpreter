use super::*;
use std::fs;
use std::sync::OnceLock;
use tempfile::TempDir;

#[test]
fn engine_environment_is_platform_minimal() {
    let command = engine_command(Path::new("synthetic-server")).unwrap();
    let mut vars = command.as_std().get_envs();
    #[cfg(windows)]
    {
        let root = system_windows_directory().unwrap();
        assert!(root.is_absolute());
        assert!(vars.next() == Some(("SystemRoot".as_ref(), Some(root.as_os_str()))));
    }
    assert!(vars.next().is_none());
}

// Only the synthetic startup tests can inject a non-catalog binding.
struct VerifiedModel<'a> {
    id: &'a str,
    path: &'a Path,
    context_window: u32,
}

struct Synthetic {
    file: File,
    path: PathBuf,
    len: u64,
}

impl Binding for Synthetic {
    #[cfg(not(target_os = "linux"))]
    fn path(&self) -> &Path {
        &self.path
    }
    fn handle(&self) -> &File {
        &self.file
    }
    fn current(&self, _: &Path, _: &str) -> bool {
        self.path.metadata().is_ok_and(|m| m.len() == self.len)
    }
}

thread_local! {static PASSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };}

impl Runtime {
    async fn fixture_lease(
        &self,
        model: VerifiedModel<'_>,
        url: &str,
        cancel: &CancellationToken,
    ) -> Result<Lease, Error> {
        self.fixture_start(model, url, cancel, None).await
    }

    async fn fixture_start(
        &self,
        model: VerifiedModel<'_>,
        url: &str,
        cancel: &CancellationToken,
        selection: Option<&CancellationToken>,
    ) -> Result<Lease, Error> {
        self.acquire_inner(
            model.id,
            model.context_window,
            url,
            cancel,
            selection,
            async {
                PASSES.set(PASSES.get() + 1);
                let bytes = fs::read(model.path).map_err(|_| Error::Model)?;
                if bytes != b"GGUFfixture" {
                    return Err(Error::Model);
                }
                Ok(Box::new(Synthetic {
                    path: model.path.to_owned(),
                    len: bytes.len() as u64,
                    file: File::open(model.path).unwrap(),
                }) as Box<dyn Binding>)
            },
        )
        .await
    }
}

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
            .fixture_lease(self.input(id), &self.url, &CancellationToken::new())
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
async fn lease_rejects_a_replacement_listener_between_requests() {
    let f = Fixture::new();
    let mut lease = f.acquire("model").await.unwrap();
    lease.check_listener().await.unwrap();
    lease
        .slot
        .lock()
        .await
        .as_mut()
        .unwrap()
        .child
        .kill()
        .await
        .unwrap();
    let foreign = TcpListener::bind(f.runtime.address).unwrap();
    assert_eq!(lease.check_listener().await, Err(Error::Child));
    drop(lease);
    f.runtime.shutdown().await.unwrap();
    drop(foreign);
    f.assert_free();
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
        .fixture_lease(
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
            f.runtime.fixture_lease(f.input("hang"), &f.url, &cancel),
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
            .fixture_lease(f.input("first"), &f.url, &CancellationToken::new())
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
                .fixture_lease(f.input("a"), url, &CancellationToken::new())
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
        engine_command(&f.binary)
            .unwrap()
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

#[test]
fn engine_listener_cannot_be_reclassified_by_url_spelling() {
    for url in [
        "http://127.0.0.1:17654/v1",
        "http://127.1:17654/other",
        "http://localhost.:17654/",
        "http://[::ffff:127.0.0.1]:17654/",
        "http://0.0.0.0:17654/",
    ] {
        assert!(is_engine_endpoint(url));
    }
    assert!(!is_engine_endpoint("http://127.0.0.1:17655/v1"));
    assert!(!is_engine_endpoint("https://gateway.example.test:17654/v1"));
}

#[tokio::test]
async fn coalesced_launch_and_live_admission_are_scoped_to_one_child() {
    let f = Fixture::new();
    PASSES.set(0);
    let prepare = async { drop(f.acquire("model").await.unwrap()) };
    let ((), turn) = tokio::join!(biased; prepare, f.acquire("model"));
    let mut lease = turn.unwrap();
    assert_eq!(PASSES.get(), 1);
    assert!(f.runtime.verified_live(f.dir.path(), "model").await);
    assert!(!f.runtime.verified_live(f.dir.path(), "other").await);
    assert!(
        !f.runtime
            .verified_live(&f.dir.path().join("other"), "model")
            .await
    );
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert_eq!(
        f.runtime
            .fixture_lease(f.input("model"), &f.url, &cancel)
            .await
            .err(),
        Some(Error::Cancelled)
    );
    assert_eq!(PASSES.get(), 1);
    lease.check_listener().await.unwrap();
    lease
        .slot
        .lock()
        .await
        .as_mut()
        .unwrap()
        .child
        .kill()
        .await
        .unwrap();
    assert!(!f.runtime.verified_live(f.dir.path(), "model").await);
    drop(lease);
    drop(f.acquire("model").await.unwrap());
    assert_eq!(PASSES.get(), 2);
    fs::write(&f.model, b"GGUFdamaged model").unwrap();
    assert!(!f.runtime.verified_live(f.dir.path(), "model").await);
    assert_eq!(f.acquire("model").await.err(), Some(Error::Model));
    assert_eq!(PASSES.get(), 3);
    fs::write(&f.model, b"GGUFfixture").unwrap();
    assert!(!f.runtime.verified_live(f.dir.path(), "model").await);
    drop(f.acquire("model").await.unwrap());
    assert_eq!(PASSES.get(), 4);
    f.runtime.shutdown().await.unwrap();
    f.assert_free();
}

#[tokio::test]
async fn idle_shutdown_never_interrupts_a_new_lease() {
    let mut f = Fixture::new();
    f.runtime.idle = Duration::from_millis(120);
    drop(f.acquire("model").await.unwrap());
    let mut lease = f.acquire("model").await.unwrap();
    tokio::time::sleep(Duration::from_millis(210)).await;
    lease.check_listener().await.unwrap();
    drop(lease);
    tokio::time::timeout(Duration::from_secs(3), async {
        while f.runtime.slot.lock().await.is_some() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    f.assert_free();
}

#[tokio::test]
async fn preparation_reuses_verification_and_withdrawal_waits_for_active_turn() {
    let f = Fixture::new();
    let selection = CancellationToken::new();
    for _ in 0..2 {
        drop(
            f.runtime
                .fixture_start(f.input("model"), &f.url, &selection, Some(&selection))
                .await
                .unwrap(),
        );
    }
    let pid = f.pid();
    let mut turn = f.acquire("model").await.unwrap();
    selection.cancel();
    tokio::task::yield_now().await;
    turn.check_listener().await.unwrap();
    assert_eq!(pid, f.pid());
    assert_eq!(PASSES.get(), 1);
    drop(turn);
    tokio::time::timeout(Duration::from_secs(3), async {
        while f.runtime.slot.lock().await.is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    f.assert_free();
    drop(f.acquire("model").await.unwrap());
    assert_eq!(PASSES.get(), 2);
    f.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn stale_withdrawal_cannot_retire_a_new_preparation() {
    let mut f = Fixture::new();
    f.runtime.idle = Duration::from_millis(200);
    let first = CancellationToken::new();
    let next = CancellationToken::new();
    for token in [&first, &next] {
        drop(
            f.runtime
                .fixture_start(f.input("model"), &f.url, token, Some(token))
                .await
                .unwrap(),
        );
    }
    first.cancel();
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert!(f.runtime.verified_live(f.dir.path(), "model").await);
    tokio::time::timeout(Duration::from_secs(3), async {
        while f.runtime.slot.lock().await.is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    f.assert_free();
}

#[tokio::test]
async fn prefix_once_per_verified_child_and_never_after_foreground_use() {
    let f = Fixture::new();
    let cancel = CancellationToken::new();
    let mut sent = 0;
    for _ in 0..2 {
        let mut lease = f
            .runtime
            .fixture_start(f.input("model"), &f.url, &cancel, Some(&cancel))
            .await
            .unwrap();
        f.runtime
            .prime_once(&mut lease, LocalPrefix::SimpleV1, &cancel, async {
                sent += 1;
                true
            })
            .await
            .unwrap();
    }
    assert_eq!(sent, 1);
    let pid = f.pid();
    drop(f.acquire("model").await.unwrap());
    assert_eq!(pid, f.pid());
    f.runtime.shutdown().await.unwrap();

    let f = Fixture::new();
    drop(f.acquire("model").await.unwrap());
    let mut lease = f
        .runtime
        .fixture_start(f.input("model"), &f.url, &cancel, Some(&cancel))
        .await
        .unwrap();
    f.runtime
        .prime_once(&mut lease, LocalPrefix::SimpleV1, &cancel, async {
            panic!("occupied slot")
        })
        .await
        .unwrap();
    drop(lease);
    f.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn preempted_prefix_is_reaped_before_the_next_turn() {
    PASSES.set(0);
    let f = Fixture::new();
    let cancel = CancellationToken::new();
    let mut lease = f
        .runtime
        .fixture_start(f.input("model"), &f.url, &cancel, Some(&cancel))
        .await
        .unwrap();
    let started = tokio::sync::Notify::new();
    let race = async {
        tokio::join!(
            f.runtime
                .prime_once(&mut lease, LocalPrefix::SimpleV1, &cancel, async {
                    started.notify_one();
                    std::future::pending().await
                }),
            async {
                started.notified().await;
                cancel.cancel();
            }
        )
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(4), race)
        .await
        .unwrap();
    assert!(matches!(result, Err(Error::Cancelled)));
    f.assert_free();
    drop(lease);
    drop(f.acquire("model").await.unwrap());
    assert_eq!(PASSES.get(), 2);
    f.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn failed_or_timed_out_prefix_leaves_no_request_or_child() {
    for timeout in [false, true] {
        let mut f = Fixture::new();
        let cancel = CancellationToken::new();
        let mut lease = f
            .runtime
            .fixture_start(f.input("model"), &f.url, &cancel, Some(&cancel))
            .await
            .unwrap();
        f.runtime.timeout = Duration::from_millis(20);
        let result = f
            .runtime
            .prime_once(&mut lease, LocalPrefix::SimpleV1, &cancel, async {
                if timeout {
                    std::future::pending().await
                } else {
                    false
                }
            })
            .await;
        assert!(matches!(
            (timeout, result),
            (true, Err(Error::Timeout)) | (false, Err(Error::Child))
        ));
        f.assert_free();
        drop(lease);
        f.runtime.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn shutdown_interrupts_an_in_flight_prefix_and_waits_for_reaping() {
    let f = Fixture::new();
    let cancel = CancellationToken::new();
    let started = tokio::sync::Notify::new();
    let mut lease = f
        .runtime
        .fixture_start(f.input("model"), &f.url, &cancel, Some(&cancel))
        .await
        .unwrap();
    let finish = async {
        let result = f
            .runtime
            .prime_once(&mut lease, LocalPrefix::SimpleV1, &cancel, async {
                started.notify_one();
                std::future::pending().await
            })
            .await;
        drop(lease);
        result
    };
    let stop = async {
        started.notified().await;
        f.runtime.shutdown().await
    };
    let (result, stopped) =
        tokio::time::timeout(Duration::from_secs(4), async { tokio::join!(finish, stop) })
            .await
            .unwrap();
    assert!(matches!(result, Err(Error::Cancelled)));
    stopped.unwrap();
    f.assert_free();
}

#[tokio::test]
async fn prefix_identity_is_scoped_to_the_child_and_active_leases_outlive_idle() {
    let mut f = Fixture::new();
    f.runtime.idle = Duration::from_millis(120);
    let selection = CancellationToken::new();
    let mut sends = 0;
    for (id, version) in [
        ("model", LocalPrefix::SimpleV1),
        ("model", LocalPrefix::AdvancedV1),
        ("model", LocalPrefix::AdvancedV1),
        ("next", LocalPrefix::AdvancedV1),
    ] {
        let mut lease = f
            .runtime
            .fixture_start(f.input(id), &f.url, &selection, Some(&selection))
            .await
            .unwrap();
        f.runtime
            .prime_once(&mut lease, version, &selection, async {
                sends += 1;
                true
            })
            .await
            .unwrap();
    }
    assert_eq!(sends, 3);
    let pid = f.pid();
    let mut turn = f.acquire("next").await.unwrap();
    tokio::time::sleep(Duration::from_millis(210)).await;
    turn.check_listener().await.unwrap();
    assert_eq!(f.pid(), pid);
    selection.cancel();
    turn.check_listener().await.unwrap();
    drop(turn);
    tokio::time::timeout(Duration::from_secs(3), async {
        while f.runtime.slot.lock().await.is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    f.assert_free();
}

#[tokio::test]
async fn dropping_inflight_prefix_withdraws_and_reaps_child() {
    let f = Fixture::new();
    let selection = CancellationToken::new();
    let mut lease = f
        .runtime
        .fixture_start(f.input("model"), &f.url, &selection, Some(&selection))
        .await
        .unwrap();
    let started = tokio::sync::Notify::new();
    tokio::select! {
        result = f.runtime.prime_once(&mut lease, LocalPrefix::AdvancedV1, &selection, async {
            started.notify_one();
            std::future::pending().await
        }) => panic!("unexpected completion: {result:?}"),
        _ = started.notified() => {}
    }
    assert!(selection.is_cancelled());
    drop(lease);
    tokio::time::timeout(Duration::from_secs(3), async {
        while f.runtime.slot.lock().await.is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    f.assert_free();
}
