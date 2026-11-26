use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::Error;
use http::Method;
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Response, StatusCode};
use tokio::fs::File;
use tokio::io::AsyncReadExt;

use proxmox_async::stream::AsyncReaderStream;
use proxmox_compression::DeflateEncoder;
use proxmox_http::Body;
use proxmox_router::{http_bail, http_err};

use crate::CompressionMethod;
use crate::compression::{StaticAcceptEncoding, StaticEncoding, StaticRepresentation};

const CHUNK_SIZE_LIMIT: u64 = 32 * 1024;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum AssetCompression {
    /// Already compressed or incompressible; serve verbatim.
    None,
    /// Worth compressing on the fly, without sidecar lookup (so `.tar` never matches `.tar.gz`).
    LiveOnly,
    /// Serve precompressed `.br`/`.gz` sidecars when present, without live compression.
    SidecarOnly,
    /// Prefer precompressed `.br`/`.gz` sidecars, falling back to on-the-fly deflate.
    SidecarOrLive,
}

impl AssetCompression {
    fn supports_sidecars(self) -> bool {
        matches!(self, Self::SidecarOnly | Self::SidecarOrLive)
    }

    fn compress_live(self) -> bool {
        matches!(self, Self::LiveOnly | Self::SidecarOrLive)
    }

    fn varies_by_encoding(self) -> bool {
        self != Self::None
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct AssetPolicy {
    content_type: &'static str,
    compression: AssetCompression,
}

fn asset_policy(filename: &Path) -> AssetPolicy {
    use AssetCompression::{LiveOnly, None, SidecarOnly, SidecarOrLive};

    let ext = filename
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase);

    let (content_type, compression) = match ext.as_deref() {
        Some("css") => ("text/css", SidecarOrLive),
        Some("html") => ("text/html", SidecarOrLive),
        Some("js" | "mjs") => ("application/javascript", SidecarOrLive),
        Some("json" | "map") => ("application/json", SidecarOrLive),
        Some("xml") => ("application/xml", SidecarOrLive),
        Some("svg") => ("image/svg+xml", SidecarOrLive),
        Some("wasm") => ("application/wasm", SidecarOnly),
        Some("png") => ("image/png", None),
        Some("ico") => ("image/x-icon", None),
        Some("gif") => ("image/gif", None),
        Some("jar") => ("application/java-archive", None),
        Some("woff") => ("application/font-woff", None),
        Some("woff2") => ("application/font-woff2", None),
        Some("ttf") => ("application/font-snft", None),
        Some("pdf") => ("application/pdf", None),
        Some("epub") => ("application/epub+zip", None),
        Some("mp3") => ("audio/mpeg", None),
        Some("oga") => ("audio/ogg", None),
        Some("tgz") => ("application/x-compressed-tar", None),
        Some("gz") => ("application/gzip", None),
        Some("br") => ("application/octet-stream", None),
        Some("zst") => ("application/zstd", None),
        _ => ("application/octet-stream", LiveOnly),
    };

    AssetPolicy {
        content_type,
        compression,
    }
}

fn with_sidecar_extension(base: &Path, ext: &str) -> PathBuf {
    let mut os = base.as_os_str().to_os_string();
    os.push(".");
    os.push(ext);
    PathBuf::from(os)
}

enum OpenOutcome {
    Regular(std::fs::File, std::fs::Metadata),
    NotRegular,
}

/// Open non-blockingly so a FIFO cannot stall a blocking worker, then `fstat` the opened fd.
fn open_regular_file(path: &Path) -> io::Result<OpenOutcome> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    Ok(if meta.is_file() {
        OpenOutcome::Regular(file, meta)
    } else {
        OpenOutcome::NotRegular
    })
}

enum StaticLookup {
    NotAcceptable,
    Selected {
        file: File,
        file_len: u64,
        content_type: &'static str,
        representation: StaticRepresentation,
        vary_accept_encoding: bool,
    },
}

fn lookup_static_file_sync(
    display_path: &str,
    base_path: PathBuf,
    accept_encoding: StaticAcceptEncoding,
) -> Result<StaticLookup, Error> {
    let policy = asset_policy(&base_path);
    let mut base = match open_regular_file(&base_path) {
        Ok(OpenOutcome::Regular(file, meta)) => Some((file, meta)),
        Ok(OpenOutcome::NotRegular) => http_bail!(
            BAD_REQUEST,
            "File access problem on '{display_path}': not a regular file"
        ),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => http_bail!(
            BAD_REQUEST,
            "File access problem on '{display_path}': {}",
            err.kind()
        ),
    };

    let vary_accept_encoding = policy.compression.varies_by_encoding();
    let base_mtime = base.as_ref().and_then(|(_, m)| m.modified().ok());

    let ranked = accept_encoding.ranked_candidates(
        policy.compression.supports_sidecars(),
        policy.compression.compress_live(),
    );
    // Also serve the plain file if the client refused it but accepts nothing else available, as
    // RFC 9110 section 12.5.3 allows. No common client refuses identity, so a 406 would only fail
    // a misbehaving one.
    for candidate in ranked.into_iter().chain([StaticRepresentation::Identity]) {
        match candidate {
            StaticRepresentation::Precompressed(encoding) => {
                let sidecar = with_sidecar_extension(&base_path, encoding.sidecar_extension());
                let Ok(OpenOutcome::Regular(file, meta)) = open_regular_file(&sidecar) else {
                    continue;
                };
                if base.is_some()
                    && !matches!(
                        (base_mtime, meta.modified().ok()),
                        (Some(base_t), Some(sidecar_t)) if sidecar_t >= base_t
                    )
                {
                    continue;
                }
                return Ok(StaticLookup::Selected {
                    file_len: meta.len(),
                    file: File::from_std(file),
                    content_type: policy.content_type,
                    representation: candidate,
                    vary_accept_encoding,
                });
            }
            StaticRepresentation::LiveDeflate | StaticRepresentation::Identity => {
                if let Some((file, meta)) = base.take() {
                    return Ok(StaticLookup::Selected {
                        file_len: meta.len(),
                        file: File::from_std(file),
                        content_type: policy.content_type,
                        representation: candidate,
                        vary_accept_encoding,
                    });
                }
            }
        }
    }

    if policy.compression.supports_sidecars() {
        for encoding in [StaticEncoding::Brotli, StaticEncoding::Gzip] {
            let sidecar = with_sidecar_extension(&base_path, encoding.sidecar_extension());
            if matches!(open_regular_file(&sidecar), Ok(OpenOutcome::Regular(..))) {
                return Ok(StaticLookup::NotAcceptable);
            }
        }
    }

    http_bail!(NOT_FOUND, "no such file: '{display_path}'")
}

fn apply_representation_headers(
    headers: &mut HeaderMap,
    content_type: &'static str,
    file_len: u64,
    representation: StaticRepresentation,
    vary_accept_encoding: bool,
) {
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    match representation {
        StaticRepresentation::Precompressed(encoding) => {
            headers.insert(header::CONTENT_ENCODING, encoding.content_encoding());
            headers.insert(header::CONTENT_LENGTH, file_len.into());
        }
        StaticRepresentation::LiveDeflate => {
            headers.insert(
                header::CONTENT_ENCODING,
                CompressionMethod::Deflate.content_encoding(),
            );
        }
        StaticRepresentation::Identity => {
            headers.insert(header::CONTENT_LENGTH, file_len.into());
        }
    }
    if vary_accept_encoding {
        headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
}

async fn build_static_body(
    mut file: File,
    file_len: u64,
    representation: StaticRepresentation,
) -> Result<Body, Error> {
    if file_len < CHUNK_SIZE_LIMIT {
        match representation {
            StaticRepresentation::LiveDeflate => {
                let mut enc = DeflateEncoder::builder(Vec::new()).zlib(true).build();
                enc.compress_vec(&mut file, CHUNK_SIZE_LIMIT as usize)
                    .await?;
                Ok(enc.into_inner().into())
            }
            StaticRepresentation::Precompressed(_) | StaticRepresentation::Identity => {
                let mut data = vec![0u8; file_len as usize];
                file.read_exact(&mut data)
                    .await
                    .map_err(|err| http_err!(BAD_REQUEST, "File read failed: {}", err))?;
                Ok(data.into())
            }
        }
    } else {
        match representation {
            StaticRepresentation::LiveDeflate => Ok(Body::wrap_stream(
                DeflateEncoder::builder(AsyncReaderStream::new(file))
                    .zlib(true)
                    .build(),
            )),
            StaticRepresentation::Precompressed(_) | StaticRepresentation::Identity => Ok(
                Body::wrap_stream(AsyncReaderStream::new(file.take(file_len))),
            ),
        }
    }
}

pub(crate) async fn handle_static_file_download(
    components: &[&str],
    filename: PathBuf,
    method: &Method,
    headers: &HeaderMap,
) -> Result<Response<Body>, Error> {
    let display_path = components.join("/");
    let is_head = *method == Method::HEAD;
    let accept_encoding = StaticAcceptEncoding::from_headers(headers);

    let lookup = tokio::task::spawn_blocking(move || {
        lookup_static_file_sync(&display_path, filename, accept_encoding)
    })
    .await
    .map_err(|err| http_err!(INTERNAL_SERVER_ERROR, "File lookup task failed: {err}"))??;

    match lookup {
        StaticLookup::NotAcceptable => Ok(Response::builder()
            .status(StatusCode::NOT_ACCEPTABLE)
            .header(header::VARY, HeaderValue::from_static("Accept-Encoding"))
            .header(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"))
            .body(Body::empty())
            .unwrap()),
        StaticLookup::Selected {
            file,
            file_len,
            content_type,
            representation,
            vary_accept_encoding,
        } => {
            let body = if is_head {
                drop(file);
                Body::empty()
            } else {
                build_static_body(file, file_len, representation).await?
            };
            let mut response = Response::builder()
                .status(StatusCode::OK)
                .body(body)
                .unwrap();
            apply_representation_headers(
                response.headers_mut(),
                content_type,
                file_len,
                representation,
                vary_accept_encoding,
            );
            Ok(response)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_policy_handles_extensions_and_precompressed_formats() {
        use AssetCompression::{LiveOnly, None, SidecarOnly, SidecarOrLive};

        for (file, content_type, compression) in [
            ("index.html", "text/html", SidecarOrLive),
            ("app.MJS", "application/javascript", SidecarOrLive),
            ("feed.xml", "application/xml", SidecarOrLive),
            ("logo.PNG", "image/png", None),
            ("font.woff2", "application/font-woff2", None),
            ("bundle.wasm", "application/wasm", SidecarOnly),
            ("bundle.WASM.GZ", "application/gzip", None),
            ("bundle.wasm.br", "application/octet-stream", None),
            ("archive.tar.zst", "application/zstd", None),
            ("archive.tar", "application/octet-stream", LiveOnly),
            ("archive", "application/octet-stream", LiveOnly),
        ] {
            assert_eq!(
                asset_policy(Path::new(file)),
                AssetPolicy {
                    content_type,
                    compression,
                },
                "failed for {file}"
            );
        }
    }
}
