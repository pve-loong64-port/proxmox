use std::sync::{Arc, Mutex};

use anyhow::Error;
use http::{Request, Response, StatusCode, header};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use proxmox_http::Body;
use proxmox_rest_server::{ApiConfig, AuthError, Redirector, RestServer, extract_cookie};
use proxmox_router::{
    ApiHandler, ApiMethod, Permission, Router, RpcEnvironment, RpcEnvironmentType, UserInformation,
};
use proxmox_schema::ObjectSchema;

async fn raw_http1(addr: std::net::SocketAddr, raw: &str) -> Result<String, Error> {
    let mut stream = TcpStream::connect(addr).await?;
    stream.write_all(raw.as_bytes()).await?;
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await?;
    Ok(String::from_utf8(buf)?)
}

async fn h2_client(
    addr: std::net::SocketAddr,
) -> Result<hyper::client::conn::http2::SendRequest<Body>, Error> {
    let tcp = TcpStream::connect(addr).await?;
    let (sender, conn) =
        hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(tcp)).await?;
    tokio::spawn(conn);
    Ok(sender)
}

#[tokio::test]
async fn http2_authority_and_redirect_host_validation() -> Result<(), Error> {
    let config =
        ApiConfig::new(".", RpcEnvironmentType::PUBLIC).index_handler_func(|_env, parts| {
            Box::pin(async move {
                let host = parts
                    .headers
                    .get(header::HOST)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                Response::builder()
                    .status(StatusCode::OK)
                    .body(Body::from(host))
                    .unwrap()
            })
        });
    let rest_server = RestServer::new(config);
    let api_listener = TcpListener::bind("127.0.0.1:0").await?;
    let api_addr = api_listener.local_addr()?;
    tokio::spawn(async move {
        let (stream, _) = api_listener.accept().await.unwrap();
        let _ = rest_server
            .api_service(&stream)
            .unwrap()
            .serve(stream, None)
            .await;
    });

    let mut api = h2_client(api_addr).await?;
    for (uri, host, expected) in [
        (
            "https://app.example.test:8007/",
            None,
            "app.example.test:8007",
        ),
        ("https://[::1]:8007/", None, "[::1]:8007"),
        ("/", Some("hostonly.example.test"), "hostonly.example.test"),
    ] {
        let mut req = Request::builder().uri(uri).body(Body::empty())?;
        if let Some(h) = host {
            req.headers_mut().insert(header::HOST, h.parse()?);
        }
        let resp = api.send_request(req).await?;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            &resp.into_body().collect().await?.to_bytes()[..],
            expected.as_bytes()
        );
    }

    for bad in [
        Request::builder().uri("/").body(Body::empty())?,
        Request::builder()
            .uri("/")
            .header(header::HOST, "")
            .body(Body::empty())?,
        Request::builder()
            .uri("https://a.example.test/")
            .header(header::HOST, "b.example.test")
            .body(Body::empty())?,
        Request::builder()
            .uri("https://user@a.example.test/")
            .body(Body::empty())?,
        {
            let mut r = Request::builder()
                .uri("https://dup.example.test/")
                .body(Body::empty())?;
            r.headers_mut()
                .append(header::HOST, "dup.example.test".parse()?);
            r.headers_mut()
                .append(header::HOST, "dup.example.test".parse()?);
            r
        },
    ] {
        assert_eq!(
            api.send_request(bad).await?.status(),
            StatusCode::BAD_REQUEST
        );
    }

    let redirector = Redirector::new();
    let redir_listener = TcpListener::bind("127.0.0.1:0").await?;
    let redir_addr = redir_listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((stream, _)) = redir_listener.accept().await {
            let svc = redirector.redirect_service();
            tokio::spawn(async move {
                let _ = svc.serve(stream, None).await;
            });
        }
    });

    let mut redir = h2_client(redir_addr).await?;
    let resp = redir
        .send_request(
            Request::builder()
                .uri("http://[::1]:8007/path")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(resp.status(), StatusCode::MOVED_PERMANENTLY);
    assert_eq!(
        resp.headers().get(header::LOCATION).unwrap(),
        "https://[::1]:8007"
    );

    assert_eq!(
        redir
            .send_request(
                Request::builder()
                    .uri("/")
                    .header(header::HOST, "")
                    .body(Body::empty())?,
            )
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );

    // HTTP/1.1 absolute-form uses URI authority when Host is present, and rejects missing Host.
    let ok = raw_http1(
        redir_addr,
        "GET http://target.example:8007/ HTTP/1.1\r\nHost: other.example\r\nConnection: close\r\n\r\n",
    )
    .await?;
    assert!(ok.starts_with("HTTP/1.1 301 "), "{ok}");
    assert!(
        ok.contains("location: https://target.example:8007\r\n"),
        "{ok}"
    );

    for bad in [
        "GET http://target.example/ HTTP/1.1\r\nConnection: close\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: \r\nConnection: close\r\n\r\n",
    ] {
        let resp = raw_http1(redir_addr, bad).await?;
        assert!(resp.starts_with("HTTP/1.1 400 "), "{resp}");
    }

    Ok(())
}

struct AllowAll;
impl UserInformation for AllowAll {
    fn is_superuser(&self, _: &str) -> bool {
        true
    }
    fn is_group_member(&self, _: &str, _: &str) -> bool {
        false
    }
    fn lookup_privs(&self, _: &str, _: &[&str]) -> u64 {
        u64::MAX
    }
}

/// Mirrors `proxmox-auth-api`: `__Host-` wins across all fields; otherwise last legacy field wins.
fn cookie_auth(headers: &http::HeaderMap) -> Option<String> {
    let mut ticket = None;
    for cookie in headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
    {
        if let Some(v) = extract_cookie(cookie, "__Host-AuthCookie") {
            return Some(v);
        }
        if let Some(v) = extract_cookie(cookie, "AuthCookie") {
            ticket = Some(v);
        }
    }
    ticket
}

fn ok_handler(_: Value, _: &ApiMethod, _: &mut dyn RpcEnvironment) -> Result<Value, Error> {
    Ok(json!("ok"))
}

const EMPTY_SCHEMA: ObjectSchema = ObjectSchema::new("Empty.", &[]);
const PROTECTED_METHOD: ApiMethod = ApiMethod::new(&ApiHandler::Sync(&ok_handler), &EMPTY_SCHEMA)
    .access(None, &Permission::Superuser)
    .protected(true);
static PROTECTED_ROUTER: Router = Router::new().get(&PROTECTED_METHOD).post(&PROTECTED_METHOD);

#[tokio::test]
async fn protected_proxy_preserves_identity_and_rebuilds_framing() -> Result<(), Error> {
    let pub_ids = Arc::new(Mutex::new(Vec::new()));
    let priv_listener = TcpListener::bind("127.0.0.1:0").await?;
    let priv_addr = priv_listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((stream, _)) = priv_listener.accept().await {
            let svc = hyper::service::service_fn(|req: Request<Incoming>| async move {
                assert_eq!(req.version(), http::Version::HTTP_11);
                assert_eq!(req.headers().get_all(header::COOKIE).iter().count(), 1);
                assert!(!req.headers().contains_key(header::TE));
                assert!(req.headers().contains_key(header::FORWARDED));

                let id = cookie_auth(req.headers()).unwrap_or_default();
                let bytes = req.into_body().collect().await.unwrap().to_bytes();
                let body = format!("{id}|{}", std::str::from_utf8(&bytes).unwrap());
                Ok::<_, hyper::Error>(
                    Response::builder()
                        .header(header::CONNECTION, "keep-alive, x-hop-only")
                        .header("x-hop-only", "drop")
                        .header("keep-alive", "timeout=5")
                        .header(header::TRAILER, "x-dropped")
                        .body(Body::from(body))
                        .unwrap(),
                )
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), svc)
                .await;
        }
    });

    let log = Arc::clone(&pub_ids);
    let config = ApiConfig::new(".", RpcEnvironmentType::PUBLIC)
        .privileged_addr(priv_addr)
        .default_api2_handler(&PROTECTED_ROUTER)
        .auth_handler_func(move |headers, _| {
            let log = Arc::clone(&log);
            Box::pin(async move {
                let Some(id) = cookie_auth(headers) else {
                    return Err(AuthError::NoData);
                };
                log.lock().unwrap().push(id.clone());
                let info: Box<dyn UserInformation + Send + Sync> = Box::new(AllowAll);
                Ok((id, info))
            })
        });

    let server = Arc::new(RestServer::new(config));
    let pub_listener = TcpListener::bind("127.0.0.1:0").await?;
    let pub_addr = pub_listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((stream, _)) = pub_listener.accept().await {
            let server = Arc::clone(&server);
            tokio::spawn(async move {
                let _ = server
                    .api_service(&stream)
                    .unwrap()
                    .serve(stream, None)
                    .await;
            });
        }
    });

    let mut h2 = h2_client(pub_addr).await?;

    // Duplicate legacy cookies + hop-by-hop/Trailer stripping: public & privileged must agree.
    let mut req = Request::builder()
        .uri("https://pbs.example.test:8007/api2/json/")
        .header(header::TE, "trailers")
        .body(Body::empty())?;
    req.headers_mut()
        .append(header::COOKIE, "AuthCookie=first@pam".parse()?);
    req.headers_mut()
        .append(header::COOKIE, "AuthCookie=second@pam".parse()?);
    let resp = h2.send_request(req).await?;
    assert_eq!(resp.status(), StatusCode::OK);
    for stripped in [
        header::CONNECTION,
        header::HeaderName::from_static("keep-alive"),
        header::HeaderName::from_static("x-hop-only"),
        header::TRAILER,
    ] {
        assert!(!resp.headers().contains_key(&stripped), "leaked {stripped}");
    }
    let body = String::from_utf8(resp.into_body().collect().await?.to_bytes().to_vec())?;
    assert_eq!(
        body,
        format!("{}|", pub_ids.lock().unwrap().last().unwrap())
    );
    assert_eq!(body, "first@pam|");

    // `__Host-` prefixed cookie still beats a preceding legacy cookie.
    let mut req = Request::builder()
        .uri("https://pbs.example.test:8007/api2/json/")
        .body(Body::empty())?;
    req.headers_mut()
        .append(header::COOKIE, "AuthCookie=legacy@pam".parse()?);
    req.headers_mut()
        .append(header::COOKIE, "__Host-AuthCookie=prefixed@pam".parse()?);
    let resp = h2.send_request(req).await?;
    assert_eq!(
        &resp.into_body().collect().await?.to_bytes()[..],
        b"prefixed@pam|"
    );

    // Unknown-length HTTP/2 GET body must survive the HTTP/1.1 hop.
    let stream_body = Body::wrap_stream(futures::stream::iter([
        Ok::<_, Error>(b"a=".to_vec()),
        Ok(b"1".to_vec()),
    ]));
    let resp = h2
        .send_request(
            Request::builder()
                .uri("https://pbs.example.test:8007/api2/json/")
                .header(header::COOKIE, "__Host-AuthCookie=h2get@pam")
                .body(stream_body)?,
        )
        .await?;
    assert_eq!(
        &resp.into_body().collect().await?.to_bytes()[..],
        b"h2get@pam|a=1"
    );

    // Chunked HTTP/1.1 GET and mixed Content-Length + chunked POST preserve their decoded body.
    let chunked_get = raw_http1(
        pub_addr,
        "GET /api2/json/ HTTP/1.1\r\nHost: pbs.test\r\nCookie: __Host-AuthCookie=h1get@pam\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n4\r\nbody\r\n0\r\n\r\n",
    )
    .await?;
    assert!(chunked_get.starts_with("HTTP/1.1 200 ") && chunked_get.ends_with("h1get@pam|body"));

    let mixed_post = raw_http1(
        pub_addr,
        "POST /api2/json/ HTTP/1.1\r\nHost: pbs.test\r\nCookie: __Host-AuthCookie=mix@pam\r\nContent-Length: 3\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n9\r\n123456789\r\n0\r\n\r\n",
    )
    .await?;
    assert!(mixed_post.starts_with("HTTP/1.1 200 ") && mixed_post.ends_with("mix@pam|123456789"));

    // `Connection: cookie` is stripped before public auth, preventing public/privileged split.
    let smuggled = raw_http1(
        pub_addr,
        "GET /api2/json/ HTTP/1.1\r\nHost: pbs.test\r\nConnection: close, cookie\r\nCookie: __Host-AuthCookie=x@pam\r\n\r\n",
    )
    .await?;
    assert!(smuggled.starts_with("HTTP/1.1 401 "), "{smuggled}");

    Ok(())
}
