use super::*;
use futures::StreamExt;
use futures::stream;
use http::Response;
use std::future::Ready;
use std::future::ready;
use tempfile::tempdir;

const DATA: &[u8] = b"GGUF\x03\0\0\0synthetic model bytes";
const ID: &str = "Qwen/Qwen2.5-Coder-0.5B-Instruct-GGUF:Q4_K_M";

fn fixture() -> Model<'static> {
    Model {
        size: DATA.len() as u64,
        digest: Sha256::digest(DATA).into(),
        ..lookup(ID).unwrap()
    }
}

fn no_http(_: Url) -> Ready<Result<HttpResponse, Error>> {
    panic!("unexpected HTTP request")
}

fn ok(data: &'static [u8]) -> HttpResponse {
    Response::new(data).into()
}

fn redirect(location: &str) -> HttpResponse {
    Response::builder()
        .status(302)
        .header(header::LOCATION, location)
        .body("")
        .unwrap()
        .into()
}

#[test]
fn only_exact_local_ids_with_complete_pins_resolve() {
    let catalog = bundled_provider_catalog_entry("local").unwrap();
    assert_eq!(catalog.models.len(), 5);
    let mut paths = std::collections::HashSet::new();
    for entry in &catalog.models {
        let model = lookup(&entry.id).unwrap();
        assert!(model.size > 1_000_000);
        assert!(paths.insert((model.repo, model.filename)));
        assert_eq!(model.url().unwrap().host_str(), Some("huggingface.co"));
    }
    for id in [
        "",
        "local",
        "Qwen/Qwen2.5-Coder-0.5B-Instruct-GGUF",
        "../file",
        &ID.to_lowercase(),
    ] {
        assert!(matches!(lookup(id), Err(Error::UnknownModel)));
    }

    let mut entry = catalog.models[0].clone();
    let pin = entry.gguf.take().unwrap();
    assert!(matches!(Model::from_entry(&entry), Err(Error::Metadata)));
    for field in ["size", "digest", "revision", "file", "path", "id"] {
        let mut bad = entry.clone();
        let artifact = bad.gguf.insert(pin.clone());
        match field {
            "size" => artifact.expected_bytes = 0,
            "digest" => artifact.sha256 = "x".repeat(64),
            "revision" => artifact.revision = "main".into(),
            "file" => artifact.filename.clear(),
            "path" => artifact.filename = "../bad-q4_k_m.gguf".into(),
            _ => bad.id = "other/../file:Q4_K_M".into(),
        }
        assert!(matches!(Model::from_entry(&bad), Err(Error::Metadata)));
    }
}

#[tokio::test]
async fn query_is_read_only_and_checks_existing_files() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("missing");
    let token = CancellationToken::new();
    assert_eq!(cached(&root, ID, &token).await.unwrap(), None);
    assert!(!root.exists());
    let path = lookup(ID).unwrap().path(&root, true).unwrap();
    fs::write(&path, DATA).unwrap();
    assert!(matches!(cached(&root, ID, &token).await, Err(Error::Size)));
    assert_eq!(fs::read(path).unwrap(), DATA);
}

#[tokio::test]
async fn verifies_before_publication_reports_progress_and_reuses_hit() {
    let dir = tempdir().unwrap();
    let model = fixture();
    let path = model.path(dir.path(), true).unwrap();
    let partial = path.with_extension("gguf.partial");
    fs::write(&partial, b"interrupted").unwrap();
    let token = CancellationToken::new();
    let mut events = vec![];
    let chunks = stream::iter([Ok::<_, io::Error>(&DATA[..3]), Ok(&DATA[3..])]);
    let mut replies = [
        redirect("https://cas-bridge.xethub.hf.co/xet-bridge-us/fixture"),
        Response::new(reqwest::Body::wrap_stream(chunks)).into(),
    ]
    .into_iter();
    let mut urls = vec![];
    let result = acquire(
        dir.path(),
        &model,
        &token,
        |event| {
            assert!(!path.exists());
            events.push(event);
        },
        |url| {
            urls.push(url);
            ready(Ok(replies.next().unwrap()))
        },
    )
    .await
    .unwrap();
    assert_eq!(result, path);
    assert_eq!(urls[0], model.url().unwrap());
    assert_eq!(urls[1].host_str(), Some("cas-bridge.xethub.hf.co"));
    assert_eq!(
        events,
        [0, 3, model.size].map(|downloaded| Progress {
            downloaded,
            total: model.size
        })
    );
    assert_eq!(fs::read(&path).unwrap(), DATA);
    assert!(!partial.exists());
    assert!(model.cached(&path).await.unwrap());
    let result = acquire(dir.path(), &model, &token, |_| panic!(), no_http)
        .await
        .unwrap();
    assert_eq!(result, path);
}

#[tokio::test]
async fn damaged_cache_is_never_returned_or_replaced() {
    let dir = tempdir().unwrap();
    let model = fixture();
    let path = model.path(dir.path(), true).unwrap();
    for (index, error) in [(0, Error::Format), (4, Error::Format), (15, Error::Digest)] {
        let mut damaged = DATA.to_vec();
        damaged[index] ^= 1;
        fs::write(&path, &damaged).unwrap();
        let result = acquire(
            dir.path(),
            &model,
            &CancellationToken::new(),
            |_| panic!(),
            no_http,
        )
        .await;
        assert_eq!(result.unwrap_err().to_string(), error.to_string());
        assert_eq!(fs::read(&path).unwrap(), damaged);
    }
}

#[tokio::test]
async fn failed_responses_never_publish_or_retain_partials() {
    let dir = tempdir().unwrap();
    let model = fixture();
    let path = model.path(dir.path(), false).unwrap();
    let mut corrupt = DATA.to_vec();
    corrupt[12] ^= 1;
    let mut invalid = DATA.to_vec();
    invalid[0] ^= 1;
    let broken = stream::iter([Ok(&DATA[..4]), Err(io::Error::other("interrupted"))]);
    for (reply, expected) in [
        (Err(Error::Transport), Error::Transport),
        (
            Ok(Response::builder().status(206).body(DATA).unwrap().into()),
            Error::Status(StatusCode::PARTIAL_CONTENT),
        ),
        (
            Ok(Response::builder()
                .header(header::CONTENT_LENGTH, "1")
                .body(DATA)
                .unwrap()
                .into()),
            Error::Size,
        ),
        (Ok(ok(&DATA[..8])), Error::Size),
        (Ok(Response::new([DATA, b"x"].concat()).into()), Error::Size),
        (Ok(Response::new(corrupt).into()), Error::Digest),
        (Ok(Response::new(invalid).into()), Error::Format),
        (
            Ok(Response::new(reqwest::Body::wrap_stream(broken)).into()),
            Error::Transport,
        ),
    ] {
        let mut reply = Some(reply);
        let result = acquire(
            dir.path(),
            &model,
            &CancellationToken::new(),
            |_| {},
            |_| ready(reply.take().unwrap()),
        )
        .await;
        assert_eq!(result.unwrap_err().to_string(), expected.to_string());
        assert!(!path.exists());
        assert!(!path.with_extension("gguf.partial").exists());
    }
}

#[tokio::test]
async fn regional_cdn_redirects_preserve_the_query_and_keep_errors_url_free() {
    for host in [
        "us.gcp.cdn.hf.co",
        "us.aws.cdn.hf.co",
        "cdn-lfs-us-1.hf.co",
        "cdn-lfs-eu-1.hf.co",
    ] {
        let target = format!("https://{host}/model?Signature=synthetic");
        let mut calls = 0;
        let result = request(&fixture(), &mut |url| {
            calls += 1;
            if calls == 1 {
                return ready(Ok(redirect(&target)));
            }
            assert!(url.as_str() == target);
            ready(Ok(Response::builder().status(403).body("").unwrap().into()))
        })
        .await;
        assert_eq!(calls, 2);
        let Err(error @ Error::Status(StatusCode::FORBIDDEN)) = result else {
            panic!("expected a CDN status error");
        };
        let message = format!("{error} {error:?}");
        assert!(!message.contains(host));
        assert!(!message.contains("synthetic"));
    }
}

#[tokio::test]
async fn regional_cdn_cannot_publish_a_wrong_digest() {
    let dir = tempdir().unwrap();
    let model = fixture();
    let path = model.path(dir.path(), false).unwrap();
    let mut corrupt = DATA.to_vec();
    corrupt[12] ^= 1;
    let mut replies = [
        redirect("https://us.gcp.cdn.hf.co/model"),
        Response::new(corrupt).into(),
    ]
    .into_iter();
    let result = acquire(
        dir.path(),
        &model,
        &CancellationToken::new(),
        |_| {},
        |_| ready(Ok(replies.next().unwrap())),
    )
    .await;
    assert!(matches!(result, Err(Error::Digest)));
    assert!(!path.exists());
    assert!(!path.with_extension("gguf.partial").exists());
}

#[tokio::test]
async fn redirects_are_bounded_and_checked_before_sending() {
    for target in [
        "http://cas-bridge.xethub.hf.co/file",
        "https://cas-bridge.xethub.hf.co.invalid/file",
        "https://user@cdn-lfs.hf.co/file",
        "https://cdn-lfs.hf.co:444/file",
        "https://127.0.0.1/file",
        "https://cdn-lfs.hf.co/loop",
        "http://us.gcp.cdn.hf.co/file",
        "https://user@us.aws.cdn.hf.co/file",
        "https://:pass@cdn-lfs-us-1.hf.co/file",
        "https://cdn-lfs-eu-1.hf.co:8443/file",
        "https://us.gcp.cdn.hf.co.invalid/file",
        "https://extra.us.aws.cdn.hf.co/file",
        "https://cdn-lfs-us-2.hf.co/file",
        "https://us.gcp.cdn.hf.co/loop",
    ] {
        let mut calls = 0;
        let result = request(&fixture(), &mut |_| {
            calls += 1;
            ready(Ok(redirect(target)))
        })
        .await;
        assert!(matches!(result, Err(Error::Redirect)));
        assert_eq!(calls, if target.ends_with("loop") { 4 } else { 1 });
    }
}

#[tokio::test]
async fn cancellation_during_stalled_transfer_releases_lock_and_cleans_up() {
    let dir = tempdir().unwrap();
    let model = fixture();
    let path = model.path(dir.path(), false).unwrap();
    let partial = path.with_extension("gguf.partial");
    let cancel = CancellationToken::new();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut started = Some(tx);
    let first = acquire(
        dir.path(),
        &model,
        &cancel,
        |event| {
            if event.downloaded > 0 {
                started.take().unwrap().send(()).unwrap();
            }
        },
        |_| {
            let body = stream::iter([Ok::<_, io::Error>(&DATA[..5])]).chain(stream::pending());
            ready(Ok(Response::new(reqwest::Body::wrap_stream(body)).into()))
        },
    );
    let second = async {
        rx.await.unwrap();
        assert!(partial.exists());
        let result = acquire(dir.path(), &model, &cancel, |_| panic!(), no_http).await;
        assert!(matches!(result, Err(Error::Busy)));
        assert!(partial.exists());
        cancel.cancel();
    };
    let (result, ()) = tokio::join!(first, second);
    assert!(matches!(result, Err(Error::Cancelled)));
    assert!(!partial.exists());
    assert!(!path.exists());
    acquire(
        dir.path(),
        &model,
        &CancellationToken::new(),
        |_| {},
        |_| ready(Ok(ok(DATA))),
    )
    .await
    .unwrap();
    assert_eq!(fs::read(path).unwrap(), DATA);
}

#[tokio::test]
async fn cancellation_before_request_or_after_final_chunk_never_publishes() {
    let dir = tempdir().unwrap();
    let model = fixture();
    let path = model.path(dir.path(), false).unwrap();
    let token = CancellationToken::new();
    token.cancel();
    let result = acquire(dir.path(), &model, &token, |_| panic!(), no_http).await;
    assert!(matches!(result, Err(Error::Cancelled)));
    assert!(!dir.path().join("huggingface").exists());

    let token = CancellationToken::new();
    let result = acquire(
        dir.path(),
        &model,
        &token,
        |event| {
            if event.downloaded == event.total {
                token.cancel();
            }
        },
        |_| ready(Ok(ok(DATA))),
    )
    .await;
    assert!(matches!(result, Err(Error::Cancelled)));
    assert!(!path.exists());
    assert!(!path.with_extension("gguf.partial").exists());
}

#[tokio::test]
async fn no_clobber_if_destination_appears_during_download() {
    let dir = tempdir().unwrap();
    let model = fixture();
    let path = model.path(dir.path(), false).unwrap();
    let result = acquire(
        dir.path(),
        &model,
        &CancellationToken::new(),
        |event| {
            if event.downloaded == event.total {
                fs::write(&path, b"other writer").unwrap();
            }
        },
        |_| ready(Ok(ok(DATA))),
    )
    .await;
    assert!(matches!(result, Err(Error::Io(e)) if e.kind() == io::ErrorKind::AlreadyExists));
    assert_eq!(fs::read(&path).unwrap(), b"other writer");
    assert!(!path.with_extension("gguf.partial").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn refuses_symlinks_in_cache() {
    use std::os::unix::fs::symlink;
    let dir = tempdir().unwrap();
    let model = fixture();
    let other = dir.path().join("other");
    fs::write(&other, DATA).unwrap();
    for extension in ["gguf", "gguf.partial", "gguf.lock"] {
        let root = dir.path().join(extension);
        let link = model.path(&root, true).unwrap().with_extension(extension);
        symlink(&other, &link).unwrap();
        let result = acquire(
            &root,
            &model,
            &CancellationToken::new(),
            |_| panic!(),
            no_http,
        )
        .await;
        assert!(matches!(result, Err(Error::UnsafePath)));
        assert!(link.is_symlink());
        assert_eq!(fs::read(&other).unwrap(), DATA);
    }
    let root = dir.path().join("linked");
    fs::create_dir(&root).unwrap();
    symlink(dir.path(), root.join("huggingface")).unwrap();
    assert!(matches!(model.path(&root, true), Err(Error::UnsafePath)));
}

#[cfg(unix)]
#[test]
fn private_model_root_is_revalidated_without_following_replacements() {
    use std::os::unix::fs::PermissionsExt;

    let state = tempdir().unwrap();
    let outside = tempdir().unwrap();
    let root = model_home(state.path(), false).unwrap();
    assert_eq!(root, state.path().join("models"));
    assert!(!root.exists());
    assert_eq!(model_home(state.path(), true).unwrap(), root);
    assert_eq!(root.metadata().unwrap().permissions().mode() & 0o077, 0);
    fs::set_permissions(&root, fs::Permissions::from_mode(0o770)).unwrap();
    assert!(model_home(state.path(), false).is_err());
    fs::rename(&root, state.path().join("previous")).unwrap();
    std::os::unix::fs::symlink(outside.path(), &root).unwrap();
    for create in [false, true] {
        assert!(model_home(state.path(), create).is_err());
    }
    assert!(outside.path().read_dir().unwrap().next().is_none());
}

thread_local! {
    pub(super) static VERIFY_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[tokio::test]
async fn publication_and_each_new_binding_verify_once() {
    let dir = tempdir().unwrap();
    let model = fixture();
    let token = CancellationToken::new();
    let root = model_home(dir.path(), true).unwrap();
    VERIFY_CALLS.set(0);
    let path = acquire(&root, &model, &token, |_| {}, |_| ready(Ok(ok(DATA))))
        .await
        .unwrap();
    assert_eq!(VERIFY_CALLS.get(), 1);
    let proof = binding::bind(dir.path(), ID, &model).await.unwrap();
    assert_eq!(VERIFY_CALLS.get(), 2);
    assert_eq!(proof.path(), path);
    for _ in 0..3 {
        assert!(proof.matches(dir.path(), ID, &model));
    }
    assert!(!proof.matches(dir.path(), "other", &model));
    assert!(!proof.matches(&dir.path().join("other"), ID, &model));
    let mut changed = fixture();
    changed.digest[0] ^= 1;
    assert!(!proof.matches(dir.path(), ID, &changed));
    assert!(!proof.current(dir.path(), ID)); // fixture is not the real pin
    assert_eq!(VERIFY_CALLS.get(), 2);
    drop(proof);
    drop(binding::bind(dir.path(), ID, &model).await.unwrap());
    assert_eq!(VERIFY_CALLS.get(), 3);
    token.cancel();
    assert!(matches!(
        open_verified(dir.path(), ID, &token).await,
        Err(Error::Cancelled)
    ));
    assert_eq!(VERIFY_CALLS.get(), 3);
}

#[cfg(unix)]
#[tokio::test]
async fn live_file_rejects_edits_replacement_links_and_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    let model = fixture();
    let root = model_home(dir.path(), true).unwrap();
    let path = model.path(&root, true).unwrap();
    fs::write(&path, DATA).unwrap();
    let bind = async || binding::bind(dir.path(), ID, &model).await.unwrap();
    let first = bind().await;
    let time = path.metadata().unwrap().modified().unwrap();
    let mut edited = DATA.to_vec();
    edited[12] ^= 1;
    fs::write(&path, edited).unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(time)
        .unwrap();
    assert!(!first.matches(dir.path(), ID, &model));
    assert!(matches!(
        binding::bind(dir.path(), ID, &model).await,
        Err(Error::Digest)
    ));
    fs::write(&path, DATA).unwrap();
    let second = bind().await;
    fs::rename(&path, dir.path().join("old")).unwrap();
    fs::write(&path, DATA).unwrap();
    assert!(!second.matches(dir.path(), ID, &model));
    let third = bind().await;
    fs::hard_link(&path, dir.path().join("link")).unwrap();
    assert!(!third.matches(dir.path(), ID, &model));
    assert!(binding::bind(dir.path(), ID, &model).await.is_err());
    fs::remove_file(dir.path().join("link")).unwrap();
    let fourth = bind().await;
    fs::set_permissions(&root, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(!fourth.matches(dir.path(), ID, &model));
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let fifth = bind().await;
    fs::remove_file(&path).unwrap();
    assert!(!fifth.matches(dir.path(), ID, &model));
    std::os::unix::fs::symlink(dir.path().join("old"), &path).unwrap();
    assert!(!fifth.matches(dir.path(), ID, &model));
    assert!(binding::bind(dir.path(), ID, &model).await.is_err());
}
