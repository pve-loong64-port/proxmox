use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use anyhow::Error;
use http::response::Parts;
use http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::net::{TcpListener, TcpStream};

use proxmox_http::Body;
use proxmox_rest_server::{ApiConfig, RestServer};
use proxmox_router::RpcEnvironmentType;

static DIR_COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Result<Self, Error> {
        let id = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("static-{name}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn write(&self, name: &str, data: &[u8]) -> Result<PathBuf, Error> {
        let path = self.0.join(name);
        fs::write(&path, data)?;
        Ok(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn set_mtime(path: &Path, time: SystemTime) -> Result<(), Error> {
    fs::OpenOptions::new()
        .write(true)
        .open(path)?
        .set_modified(time)?;
    Ok(())
}

async fn spawn_server(
    dir: PathBuf,
) -> Result<hyper::client::conn::http2::SendRequest<Body>, Error> {
    let rest_server = RestServer::new(ApiConfig::new(dir, RpcEnvironmentType::PUBLIC));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let _ = rest_server
            .api_service(&stream)
            .unwrap()
            .serve(stream, None)
            .await;
    });
    let (sender, conn) = hyper::client::conn::http2::handshake(
        TokioExecutor::new(),
        TokioIo::new(TcpStream::connect(addr).await?),
    )
    .await?;
    tokio::spawn(conn);
    Ok(sender)
}

async fn send(
    sender: &mut hyper::client::conn::http2::SendRequest<Body>,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
) -> Result<(Parts, Vec<u8>), Error> {
    let mut builder = Request::builder()
        .method(method)
        .uri(format!("https://host.test{path}"));
    for &(k, v) in headers {
        builder = builder.header(k, v);
    }
    let resp = sender.send_request(builder.body(Body::empty())?).await?;
    let (parts, body) = resp.into_parts();
    let bytes = body.collect().await?.to_bytes().to_vec();
    Ok((parts, bytes))
}

#[tokio::test]
async fn precompressed_sidecars_negotiation_and_fallbacks() -> Result<(), Error> {
    let dir = TempDir::new("sidecars")?;
    let now = SystemTime::now();
    let older = now - Duration::from_secs(60);

    set_mtime(&dir.write("app.js", b"console.log('plain');")?, older)?;
    set_mtime(&dir.write("app.js.br", b"BR_DATA")?, now)?;
    set_mtime(&dir.write("app.js.gz", b"GZ_DATA")?, now)?;

    set_mtime(&dir.write("stale.js.br", b"STALE_BR")?, older)?;
    set_mtime(&dir.write("stale.js", b"fresh")?, now)?;
    set_mtime(&dir.write("stale.js.gz", b"FRESH_GZ")?, now)?;

    dir.write("unreadable.js", b"plain")?;
    let unread_br = dir.write("unreadable.js.br", b"NO")?;
    dir.write("unreadable.js.gz", b"OK_GZ")?;
    fs::set_permissions(&unread_br, fs::Permissions::from_mode(0o000))?;

    dir.write("only.wasm.br", b"BR_ONLY")?;
    dir.write("direct.wasm.gz", b"RAW_GZ")?;
    dir.write("backup.tar.gz", b"ARCHIVE")?;
    dir.write("logo.png", b"PNG")?;

    let mut client = spawn_server(dir.0.clone()).await?;

    // Browser header picks .br sidecar with Vary and exact length.
    let (p, b) = send(
        &mut client,
        Method::GET,
        "/app.js",
        &[("accept-encoding", "gzip, deflate, br")],
    )
    .await?;
    assert_eq!(p.status, StatusCode::OK);
    assert_eq!(
        p.headers.get(header::CONTENT_TYPE).unwrap(),
        "application/javascript"
    );
    assert_eq!(p.headers.get(header::CONTENT_ENCODING).unwrap(), "br");
    assert_eq!(p.headers.get(header::VARY).unwrap(), "Accept-Encoding");
    assert_eq!(p.headers.get(header::CONTENT_LENGTH).unwrap(), "7");
    assert_eq!(b, b"BR_DATA");

    // Client weighing deflate above gzip gets live deflate.
    let (p, _) = send(
        &mut client,
        Method::GET,
        "/app.js",
        &[("accept-encoding", "gzip;q=0.1, deflate;q=1")],
    )
    .await?;
    assert_eq!(p.status, StatusCode::OK);
    assert_eq!(p.headers.get(header::CONTENT_ENCODING).unwrap(), "deflate");

    // Stale .br falls through to fresh .gz.
    let (p, b) = send(
        &mut client,
        Method::GET,
        "/stale.js",
        &[("accept-encoding", "br, gzip")],
    )
    .await?;
    assert_eq!(p.headers.get(header::CONTENT_ENCODING).unwrap(), "gzip");
    assert_eq!(b, b"FRESH_GZ");

    // Unreadable preferred .br falls back to readable .gz (when non-root).
    if unsafe { libc::geteuid() } != 0 {
        let (p, b) = send(
            &mut client,
            Method::GET,
            "/unreadable.js",
            &[("accept-encoding", "br, gzip")],
        )
        .await?;
        assert_eq!(p.headers.get(header::CONTENT_ENCODING).unwrap(), "gzip");
        assert_eq!(b, b"OK_GZ");
    }

    // Sidecar-only .wasm.br matches `*, identity;q=0` and returns 406+Vary when unaccepted.
    let (p, b) = send(
        &mut client,
        Method::GET,
        "/only.wasm",
        &[("accept-encoding", "*, identity;q=0")],
    )
    .await?;
    assert_eq!(p.status, StatusCode::OK);
    assert_eq!(
        p.headers.get(header::CONTENT_TYPE).unwrap(),
        "application/wasm"
    );
    assert_eq!(p.headers.get(header::CONTENT_ENCODING).unwrap(), "br");
    assert_eq!(b, b"BR_ONLY");

    let (p, _) = send(
        &mut client,
        Method::GET,
        "/only.wasm",
        &[("accept-encoding", "gzip")],
    )
    .await?;
    assert_eq!(p.status, StatusCode::NOT_ACCEPTABLE);
    assert_eq!(p.headers.get(header::VARY).unwrap(), "Accept-Encoding");
    assert_eq!(p.headers.get(header::CACHE_CONTROL).unwrap(), "no-cache");

    // Refusing identity on an uncompressed-only asset still serves the plain file.
    let (p, b) = send(
        &mut client,
        Method::GET,
        "/logo.png",
        &[("accept-encoding", "identity;q=0")],
    )
    .await?;
    assert_eq!(p.status, StatusCode::OK);
    assert!(p.headers.get(header::CONTENT_ENCODING).is_none());
    assert_eq!(b, b"PNG");

    // Literal .wasm.gz is served verbatim without live compression; .tar never resolves to .tar.gz.
    let (p, b) = send(
        &mut client,
        Method::GET,
        "/direct.wasm.gz",
        &[("accept-encoding", "deflate")],
    )
    .await?;
    assert_eq!(
        p.headers.get(header::CONTENT_TYPE).unwrap(),
        "application/gzip"
    );
    assert!(p.headers.get(header::CONTENT_ENCODING).is_none());
    assert_eq!(b, b"RAW_GZ");

    let (p, _) = send(
        &mut client,
        Method::GET,
        "/backup.tar",
        &[("accept-encoding", "gzip")],
    )
    .await?;
    assert_eq!(p.status, StatusCode::NOT_FOUND);

    let _ = fs::set_permissions(&unread_br, fs::Permissions::from_mode(0o644));
    Ok(())
}

#[tokio::test]
async fn head_requests_match_get_headers_and_suppress_h2_error_bodies() -> Result<(), Error> {
    let dir = TempDir::new("head")?;
    dir.write("app.js", b"console.log(1);")?;
    dir.write("app.js.br", b"BR_HEAD_BODY")?;
    dir.write("plain.css", b"body{}")?;
    let secret = dir.write("secret.js", b"secret")?;
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o000))?;

    let mut client = spawn_server(dir.0.clone()).await?;

    // Fixed-length sidecar HEAD advertises Content-Length and sends no body.
    let (p, b) = send(
        &mut client,
        Method::HEAD,
        "/app.js",
        &[("accept-encoding", "br")],
    )
    .await?;
    assert_eq!(p.status, StatusCode::OK);
    assert_eq!(p.headers.get(header::CONTENT_ENCODING).unwrap(), "br");
    assert_eq!(p.headers.get(header::CONTENT_LENGTH).unwrap(), "12");
    assert!(b.is_empty());

    // Live-deflate HEAD omits Content-Length and sends no body.
    let (p, b) = send(
        &mut client,
        Method::HEAD,
        "/plain.css",
        &[("accept-encoding", "deflate")],
    )
    .await?;
    assert_eq!(p.status, StatusCode::OK);
    assert_eq!(p.headers.get(header::CONTENT_ENCODING).unwrap(), "deflate");
    assert!(p.headers.get(header::CONTENT_LENGTH).is_none());
    assert!(b.is_empty());

    // HTTP/2 HEAD error responses (missing file 404, dynamic index 400) collect empty bodies.
    let (p, b) = send(&mut client, Method::HEAD, "/missing.js", &[]).await?;
    assert_eq!(p.status, StatusCode::NOT_FOUND);
    assert!(b.is_empty());

    let (p, b) = send(&mut client, Method::HEAD, "/", &[]).await?;
    assert_eq!(p.status, StatusCode::BAD_REQUEST);
    assert!(b.is_empty());

    // Unreadable file fails HEAD rather than succeeding from stat alone.
    if unsafe { libc::geteuid() } != 0 {
        let (p, b) = send(&mut client, Method::HEAD, "/secret.js", &[]).await?;
        assert_eq!(p.status, StatusCode::BAD_REQUEST);
        assert!(b.is_empty());
    }

    let _ = fs::set_permissions(&secret, fs::Permissions::from_mode(0o644));
    Ok(())
}

#[tokio::test]
async fn etag_conditional_caching_returns_304_per_representation() -> Result<(), Error> {
    let dir = TempDir::new("etag")?;
    let past = SystemTime::now() - Duration::from_secs(120);

    for (name, data) in [
        ("app.js", &b"plain"[..]),
        ("app.js.br", &b"BR_BODY"[..]),
        ("app.js.gz", &b"GZ_BODY"[..]),
    ] {
        set_mtime(&dir.write(name, data)?, past)?;
    }
    let secret = dir.write("secret.js", b"secret")?;
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o000))?;

    let mut client = spawn_server(dir.0.clone()).await?;

    // Initial GET emits Cache-Control: no-cache, weak ETag, and Vary.
    let (p, b) = send(
        &mut client,
        Method::GET,
        "/app.js",
        &[("accept-encoding", "br")],
    )
    .await?;
    assert_eq!(p.status, StatusCode::OK);
    assert_eq!(p.headers.get(header::CACHE_CONTROL).unwrap(), "no-cache");
    assert_eq!(p.headers.get(header::VARY).unwrap(), "Accept-Encoding");
    let br_etag = p.headers.get(header::ETAG).unwrap().to_str()?.to_string();
    assert!(br_etag.starts_with("W/\""));
    assert_eq!(b, b"BR_BODY");

    // Matching If-None-Match returns 304 with empty body; different encoding does not match.
    let (p, b) = send(
        &mut client,
        Method::GET,
        "/app.js",
        &[("accept-encoding", "br"), ("if-none-match", &br_etag)],
    )
    .await?;
    assert_eq!(p.status, StatusCode::NOT_MODIFIED);
    assert_eq!(p.headers.get(header::CACHE_CONTROL).unwrap(), "no-cache");
    assert_eq!(p.headers.get(header::ETAG).unwrap(), br_etag.as_str());
    assert_eq!(p.headers.get(header::VARY).unwrap(), "Accept-Encoding");
    assert!(b.is_empty());

    let (p, b) = send(
        &mut client,
        Method::GET,
        "/app.js",
        &[("accept-encoding", "gzip"), ("if-none-match", &br_etag)],
    )
    .await?;
    assert_eq!(p.status, StatusCode::OK);
    assert_eq!(b, b"GZ_BODY");

    // Unreadable file fails even with `If-None-Match: *`.
    if unsafe { libc::geteuid() } != 0 {
        let (p, _) = send(
            &mut client,
            Method::GET,
            "/secret.js",
            &[("if-none-match", "*")],
        )
        .await?;
        assert_eq!(p.status, StatusCode::BAD_REQUEST);
    }

    let _ = fs::set_permissions(&secret, fs::Permissions::from_mode(0o644));
    Ok(())
}

#[tokio::test]
async fn last_modified_and_if_modified_since_revalidation() -> Result<(), Error> {
    let dir = TempDir::new("last-modified")?;
    let now = SystemTime::now();
    let past = now - Duration::from_secs(120);

    set_mtime(&dir.write("app.js", b"plain")?, past)?;
    set_mtime(&dir.write("app.js.br", b"BR_BODY")?, past)?;
    set_mtime(
        &dir.write("future.js", b"future")?,
        now + Duration::from_secs(3600),
    )?;

    let mut client = spawn_server(dir.0.clone()).await?;

    let (p, b) = send(
        &mut client,
        Method::GET,
        "/app.js",
        &[("accept-encoding", "br")],
    )
    .await?;
    assert_eq!(p.status, StatusCode::OK);
    let last_mod = p
        .headers
        .get(header::LAST_MODIFIED)
        .unwrap()
        .to_str()?
        .to_string();
    assert_eq!(b, b"BR_BODY");

    // Single If-Modified-Since returns 304 and echoes Last-Modified.
    let (p, b) = send(
        &mut client,
        Method::GET,
        "/app.js",
        &[("accept-encoding", "br"), ("if-modified-since", &last_mod)],
    )
    .await?;
    assert_eq!(p.status, StatusCode::NOT_MODIFIED);
    assert_eq!(
        p.headers.get(header::LAST_MODIFIED).unwrap(),
        last_mod.as_str()
    );
    assert!(b.is_empty());

    // Duplicate If-Modified-Since is ignored per RFC 9110 section 13.1.3.
    let (p, b) = send(
        &mut client,
        Method::GET,
        "/app.js",
        &[
            ("accept-encoding", "br"),
            ("if-modified-since", &last_mod),
            ("if-modified-since", &last_mod),
        ],
    )
    .await?;
    assert_eq!(p.status, StatusCode::OK);
    assert_eq!(b, b"BR_BODY");

    // If-None-Match takes precedence over If-Modified-Since even when mismatched.
    let (p, b) = send(
        &mut client,
        Method::GET,
        "/app.js",
        &[
            ("accept-encoding", "br"),
            ("if-none-match", "\"stale\""),
            ("if-modified-since", &last_mod),
        ],
    )
    .await?;
    assert_eq!(p.status, StatusCode::OK);
    assert_eq!(b, b"BR_BODY");

    // Future mtime is clamped to origination time in Last-Modified.
    let before = SystemTime::now();
    let (p, _) = send(&mut client, Method::GET, "/future.js", &[]).await?;
    let after = SystemTime::now();
    let parsed_lm: SystemTime = p
        .headers
        .get(header::LAST_MODIFIED)
        .unwrap()
        .to_str()?
        .parse::<httpdate::HttpDate>()?
        .into();
    assert!(parsed_lm <= after + Duration::from_secs(1));
    assert!(parsed_lm + Duration::from_secs(2) >= before);

    Ok(())
}
