use anyhow::{Error, bail, format_err};
use std::net::Ipv6Addr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use futures::*;
use http::Uri;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::connect::dns::{GaiResolver, Name};
use hyper_util::rt::TokioIo;
use openssl::ssl::SslConnector;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_openssl::SslStream;

use proxmox_rate_limiter::ShareableRateLimit;
use proxmox_sys::linux::socket::set_tcp_keepalive;

use crate::proxy_config::ProxyConfig;
use crate::uri::build_authority;

use super::tls::MaybeTlsStream;
use crate::RateLimitedStream;

type SharedRateLimit = Arc<dyn ShareableRateLimit>;

#[derive(Clone)]
pub struct HttpsConnector<T = GaiResolver> {
    connector: HttpConnector<T>,
    ssl_connector: Arc<SslConnector>,
    proxy: Option<ProxyConfig>,
    tcp_keepalive: u32,
    read_limiter: Option<SharedRateLimit>,
    write_limiter: Option<SharedRateLimit>,
}

// Uri::host() retains the brackets. OpenSSL needs a bare IP address to suppress SNI and verify
// the certificate against IP rather than DNS subject alternative names.
fn tls_host(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .filter(|s| s.parse::<Ipv6Addr>().is_ok())
        .unwrap_or(host)
}

impl<T> HttpsConnector<T> {
    pub fn with_connector(
        mut connector: HttpConnector<T>,
        ssl_connector: SslConnector,
        tcp_keepalive: u32,
    ) -> Self {
        connector.enforce_http(false);
        Self {
            connector,
            ssl_connector: Arc::new(ssl_connector),
            proxy: None,
            tcp_keepalive,
            read_limiter: None,
            write_limiter: None,
        }
    }

    pub fn set_proxy(&mut self, proxy: ProxyConfig) {
        self.proxy = Some(proxy);
    }

    pub fn set_read_limiter(&mut self, limiter: Option<SharedRateLimit>) {
        self.read_limiter = limiter;
    }

    pub fn set_write_limiter(&mut self, limiter: Option<SharedRateLimit>) {
        self.write_limiter = limiter;
    }

    async fn secure_stream<S: AsyncRead + AsyncWrite + Unpin>(
        tcp_stream: S,
        ssl_connector: &SslConnector,
        host: &str,
    ) -> Result<MaybeTlsStream<S>, Error> {
        let config = ssl_connector.configure()?;
        let mut conn: SslStream<S> = SslStream::new(config.into_ssl(tls_host(host))?, tcp_stream)?;
        Pin::new(&mut conn).connect().await?;
        Ok(MaybeTlsStream::Secured(conn))
    }

    fn parse_status_line(status_line: &str) -> Result<(), Error> {
        if !(status_line.starts_with("HTTP/1.1 200") || status_line.starts_with("HTTP/1.0 200")) {
            bail!("proxy connect failed - invalid status: {}", status_line)
        }
        Ok(())
    }

    async fn parse_connect_response<R: AsyncRead + Unpin>(stream: &mut R) -> Result<(), Error> {
        let mut data: Vec<u8> = Vec::new();
        let mut buffer = [0u8; 256];
        const END_MARK: &[u8; 4] = b"\r\n\r\n";

        'outer: loop {
            let n = stream.read(&mut buffer[..]).await?;
            if n == 0 {
                break;
            }
            let search_start = if data.len() > END_MARK.len() {
                data.len() - END_MARK.len() + 1
            } else {
                0
            };
            data.extend(&buffer[..n]);
            if data.len() >= END_MARK.len() {
                if let Some(pos) = data[search_start..]
                    .windows(END_MARK.len())
                    .position(|w| w == END_MARK)
                {
                    let response = String::from_utf8_lossy(&data);
                    let status_line = match response.split("\r\n").next() {
                        Some(status) => status,
                        None => bail!("missing newline"),
                    };
                    Self::parse_status_line(status_line)?;

                    if pos != data.len() - END_MARK.len() {
                        bail!("unexpected data after connect response");
                    }
                    break 'outer;
                }
            }
            if data.len() > 1024 * 32 {
                // max 32K (random chosen limit)
                bail!("too many bytes");
            }
        }
        Ok(())
    }
}

impl<T> tower_service::Service<Uri> for HttpsConnector<T>
where
    T: tower_service::Service<Name> + Clone + Send + Sync + 'static,
    T::Future: Send,
    T::Error: Into<Box<dyn std::error::Error + Send + Sync + 'static>>,
    T::Response: std::iter::Iterator<Item = std::net::SocketAddr>,
{
    type Response = TokioIo<MaybeTlsStream<RateLimitedStream<TcpStream>>>;
    type Error = Error;
    #[allow(clippy::type_complexity)]
    type Future =
        Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send + 'static>>;

    fn poll_ready(&mut self, ctx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.connector.poll_ready(ctx).map_err(|err| err.into())
    }

    fn call(&mut self, dst: Uri) -> Self::Future {
        let mut connector = self.connector.clone();
        let ssl_connector = Arc::clone(&self.ssl_connector);
        let is_https = dst.scheme() == Some(&http::uri::Scheme::HTTPS);
        let host = match dst.host() {
            Some(host) => host.to_owned(),
            None => {
                return futures::future::err(format_err!("missing URL scheme")).boxed();
            }
        };
        let port = dst.port_u16().unwrap_or(if is_https { 443 } else { 80 });
        let keepalive = self.tcp_keepalive;
        let read_limiter = self.read_limiter.clone();
        let write_limiter = self.write_limiter.clone();

        if let Some(ref proxy) = self.proxy {
            let use_connect = is_https || proxy.force_connect;

            let proxy_authority = match build_authority(&proxy.host, proxy.port) {
                Ok(authority) => authority,
                Err(err) => return futures::future::err(err.into()).boxed(),
            };

            let proxy_uri = match Uri::builder()
                .scheme("http")
                .authority(proxy_authority.as_str())
                .path_and_query("/")
                .build()
            {
                Ok(uri) => uri,
                Err(err) => return futures::future::err(err.into()).boxed(),
            };

            let authorization = proxy.authorization.clone();

            if use_connect {
                async move {
                    use std::fmt::Write as _;
                    let tcp_stream = connector
                        .call(proxy_uri)
                        .await
                        .map_err(|err| {
                            format_err!("error connecting to {} - {}", proxy_authority, err)
                        })?
                        .into_inner();

                    let _ = set_tcp_keepalive(&tcp_stream, keepalive);

                    let mut tcp_stream =
                        RateLimitedStream::with_limiter(tcp_stream, read_limiter, write_limiter);

                    let mut connect_request = format!("CONNECT {host}:{port} HTTP/1.1\r\n");
                    if let Some(authorization) = authorization {
                        let _ = write!(
                            connect_request,
                            "Proxy-Authorization: Basic {}\r\n",
                            proxmox_base64::encode(authorization)
                        );
                    }
                    let _ = write!(connect_request, "Host: {host}:{port}\r\n\r\n");

                    tcp_stream.write_all(connect_request.as_bytes()).await?;
                    tcp_stream.flush().await?;

                    Self::parse_connect_response(&mut tcp_stream).await?;

                    if is_https {
                        Self::secure_stream(tcp_stream, &ssl_connector, &host)
                            .await
                            .map(TokioIo::new)
                    } else {
                        Ok(TokioIo::new(MaybeTlsStream::Normal(tcp_stream)))
                    }
                }
                .boxed()
            } else {
                async move {
                    let tcp_stream = connector
                        .call(proxy_uri)
                        .await
                        .map_err(|err| {
                            format_err!("error connecting to {} - {}", proxy_authority, err)
                        })?
                        .into_inner();

                    let _ = set_tcp_keepalive(&tcp_stream, keepalive);

                    let tcp_stream =
                        RateLimitedStream::with_limiter(tcp_stream, read_limiter, write_limiter);

                    Ok(TokioIo::new(MaybeTlsStream::Proxied(tcp_stream)))
                }
                .boxed()
            }
        } else {
            async move {
                let dst_str = dst.to_string(); // for error messages
                let tcp_stream = connector
                    .call(dst)
                    .await
                    .map_err(|err| format_err!("error connecting to {} - {}", dst_str, err))?
                    .into_inner();

                let _ = set_tcp_keepalive(&tcp_stream, keepalive);

                let tcp_stream =
                    RateLimitedStream::with_limiter(tcp_stream, read_limiter, write_limiter);

                if is_https {
                    Self::secure_stream(tcp_stream, &ssl_connector, &host)
                        .await
                        .map(TokioIo::new)
                } else {
                    Ok(TokioIo::new(MaybeTlsStream::Normal(tcp_stream)))
                }
            }
            .boxed()
        }
    }
}

#[cfg(test)]
mod tests {
    use openssl::asn1::Asn1Time;
    use openssl::bn::BigNum;
    use openssl::hash::MessageDigest;
    use openssl::pkey::PKey;
    use openssl::rsa::Rsa;
    use openssl::ssl::{NameType, Ssl, SslAcceptor, SslMethod, SslVerifyMode};
    use openssl::x509::extension::SubjectAlternativeName;
    use openssl::x509::{X509, X509NameBuilder};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tower_service::Service;

    use super::*;

    fn test_ip_cert(ip_san: &str) -> (PKey<openssl::pkey::Private>, X509) {
        let rsa = Rsa::generate(2048).unwrap();
        let key = PKey::from_rsa(rsa).unwrap();

        let mut name = X509NameBuilder::new().unwrap();
        name.append_entry_by_text("CN", ip_san).unwrap();
        let name = name.build();

        let mut builder = X509::builder().unwrap();
        builder.set_version(2).unwrap();
        let serial = BigNum::from_u32(1).unwrap().to_asn1_integer().unwrap();
        builder.set_serial_number(&serial).unwrap();
        builder.set_subject_name(&name).unwrap();
        builder.set_issuer_name(&name).unwrap();
        builder.set_pubkey(&key).unwrap();
        let not_before = Asn1Time::days_from_now(0).unwrap();
        let not_after = Asn1Time::days_from_now(1).unwrap();
        builder.set_not_before(&not_before).unwrap();
        builder.set_not_after(&not_after).unwrap();

        let san = SubjectAlternativeName::new()
            .ip(ip_san)
            .build(&builder.x509v3_context(None, None))
            .unwrap();
        builder.append_extension(san).unwrap();
        builder.sign(&key, MessageDigest::sha256()).unwrap();

        (key, builder.build())
    }

    fn test_client_connector(cert: &X509) -> SslConnector {
        let mut builder = SslConnector::builder(SslMethod::tls()).unwrap();
        builder.cert_store_mut().add_cert(cert.clone()).unwrap();
        builder.set_verify(SslVerifyMode::PEER);
        builder.build()
    }

    fn test_acceptor(key: &PKey<openssl::pkey::Private>, cert: &X509) -> SslAcceptor {
        let mut acceptor = SslAcceptor::mozilla_intermediate_v5(SslMethod::tls()).unwrap();
        acceptor.set_private_key(key).unwrap();
        acceptor.set_certificate(cert).unwrap();
        acceptor.build()
    }

    #[test]
    fn tls_host_unbrackets_ipv6_literals_only() {
        assert_eq!(tls_host("[::1]"), "::1");
        assert_eq!(tls_host("[2001:db8::1]"), "2001:db8::1");
        assert_eq!(tls_host("127.0.0.1"), "127.0.0.1");
        assert_eq!(tls_host("example.com"), "example.com");
        assert_eq!(tls_host("[not-an-ip]"), "[not-an-ip]");
    }

    #[tokio::test]
    async fn secure_stream_verifies_bracketed_ipv6_san_without_sni() {
        let (key, cert) = test_ip_cert("::1");
        let client_ssl = test_client_connector(&cert);
        let acceptor = test_acceptor(&key, &cert);

        // Matching bracketed IPv6 literal verifies against IP SAN and omits SNI.
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let server_ctx = acceptor.context().to_owned();
        let server_task = tokio::spawn(async move {
            let mut tls = SslStream::new(Ssl::new(&server_ctx).unwrap(), server_io).unwrap();
            Pin::new(&mut tls).accept().await.unwrap();
            let sni = tls.ssl().servername(NameType::HOST_NAME).map(str::to_owned);
            let mut buf = [0u8; 4];
            tls.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"ping");
            sni
        });

        let mut secured =
            HttpsConnector::<GaiResolver>::secure_stream(client_io, &client_ssl, "[::1]")
                .await
                .unwrap();
        secured.write_all(b"ping").await.unwrap();
        secured.flush().await.unwrap();
        assert_eq!(server_task.await.unwrap(), None);

        // Mismatched bracketed IPv6 literal must fail certificate verification.
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let server_ctx = acceptor.context().to_owned();
        let server_task = tokio::spawn(async move {
            let mut tls = SslStream::new(Ssl::new(&server_ctx).unwrap(), server_io).unwrap();
            let _ = Pin::new(&mut tls).accept().await;
        });

        assert!(
            HttpsConnector::<GaiResolver>::secure_stream(client_io, &client_ssl, "[::2]")
                .await
                .is_err()
        );
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn connector_connects_to_ipv6_https_uri() {
        let Ok(listener) = tokio::net::TcpListener::bind("[::1]:0").await else {
            return;
        };
        let port = listener.local_addr().unwrap().port();
        let (key, cert) = test_ip_cert("::1");
        let client_ssl = test_client_connector(&cert);
        let acceptor = test_acceptor(&key, &cert);

        let server_task = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut tls = SslStream::new(Ssl::new(acceptor.context()).unwrap(), tcp).unwrap();
            Pin::new(&mut tls).accept().await.unwrap();
            assert_eq!(tls.ssl().servername(NameType::HOST_NAME), None);
        });

        let mut connector = HttpsConnector::with_connector(HttpConnector::new(), client_ssl, 0);
        let uri: Uri = format!("https://[::1]:{port}/").parse().unwrap();
        let _stream = connector.call(uri).await.unwrap();
        server_task.await.unwrap();
    }
}
