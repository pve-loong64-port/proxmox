use anyhow::Error;
use http::{Request, Response, StatusCode, header};
use http_body_util::BodyExt;
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use proxmox_http::Body;
use proxmox_rest_server::{ApiConfig, Redirector, RestServer};
use proxmox_router::RpcEnvironmentType;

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
