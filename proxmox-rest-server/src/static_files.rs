use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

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
const CACHE_CONTROL_NO_CACHE: &str = "no-cache";
// `httpdate::HttpDate::from(SystemTime)` panics outside `[1970-01-01, 9999-12-31]`.
const MAX_HTTP_DATE_SECS: u64 = 253_402_300_800;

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
        mtime: Option<SystemTime>,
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
                let sidecar_mtime = meta.modified().ok();
                if base.is_some()
                    && !matches!(
                        (base_mtime, sidecar_mtime),
                        (Some(base_t), Some(sidecar_t)) if sidecar_t >= base_t
                    )
                {
                    continue;
                }
                return Ok(StaticLookup::Selected {
                    file_len: meta.len(),
                    mtime: sidecar_mtime,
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
                        mtime: meta.modified().ok(),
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

fn system_time_to_http_date(time: SystemTime) -> Option<httpdate::HttpDate> {
    let secs = time.duration_since(UNIX_EPOCH).ok()?.as_secs();
    (secs < MAX_HTTP_DATE_SECS).then(|| httpdate::HttpDate::from(time))
}

fn format_static_etag(mtime: SystemTime, len: u64, representation: StaticRepresentation) -> String {
    let (secs, nanos) = match mtime.duration_since(UNIX_EPOCH) {
        Ok(d) => (
            i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
            d.subsec_nanos(),
        ),
        Err(err) => {
            let d = err.duration();
            let secs = i64::try_from(d.as_secs()).unwrap_or(i64::MAX);
            if d.subsec_nanos() == 0 {
                (-secs, 0)
            } else {
                (-secs - 1, 1_000_000_000 - d.subsec_nanos())
            }
        }
    };
    let suffix = match representation {
        StaticRepresentation::Precompressed(StaticEncoding::Brotli) => "-br",
        StaticRepresentation::Precompressed(StaticEncoding::Gzip) => "-gzip",
        StaticRepresentation::LiveDeflate => "-deflate",
        StaticRepresentation::Identity => "",
    };
    format!("W/\"{secs:x}-{nanos:x}-{len:x}{suffix}\"")
}

/// Evaluate `If-None-Match` (weak comparison on raw header bytes, RFC 9110 sections 8.8.3 and
/// 13.1.2). Returns `None` if no `If-None-Match` header is present.
fn match_if_none_match(headers: &HeaderMap, current_etag: Option<&str>) -> Option<bool> {
    let mut iter = headers.get_all(header::IF_NONE_MATCH).iter().peekable();
    iter.peek()?;

    let current = current_etag.map(|t| t.strip_prefix("W/").unwrap_or(t).as_bytes());
    let mut members = 0usize;
    let mut saw_star = false;
    let mut matched = false;

    for value in iter {
        let bytes = value.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            while i < bytes.len() && (bytes[i] == b',' || bytes[i].is_ascii_whitespace()) {
                i += 1;
            }
            let start = i;
            let mut in_quotes = false;
            while i < bytes.len() {
                match bytes[i] {
                    b'"' => in_quotes = !in_quotes,
                    b',' if !in_quotes => break,
                    _ => {}
                }
                i += 1;
            }
            if in_quotes || start == i {
                break;
            }
            let token = bytes[start..i].trim_ascii();
            members += 1;
            if token == b"*" {
                saw_star = true;
            } else if let Some(cur) = current
                && token.strip_prefix(b"W/").unwrap_or(token) == cur
            {
                matched = true;
            }
        }
    }

    Some(matched || (saw_star && members == 1))
}

fn is_not_modified(
    headers: &HeaderMap,
    etag: Option<&str>,
    last_modified: Option<httpdate::HttpDate>,
) -> bool {
    // RFC 9110 section 13.1.3: ignore If-Modified-Since whenever If-None-Match is present.
    if let Some(matched) = match_if_none_match(headers, etag) {
        return matched;
    }
    let mut ims = headers.get_all(header::IF_MODIFIED_SINCE).iter();
    let Some(ims_date) = (match ims.next() {
        Some(v) if ims.next().is_none() => v
            .to_str()
            .ok()
            .and_then(|raw| raw.parse::<httpdate::HttpDate>().ok()),
        _ => None,
    }) else {
        return false;
    };
    last_modified.is_some_and(|lm| lm <= ims_date)
}

fn apply_cache_headers(
    headers: &mut HeaderMap,
    etag: Option<&str>,
    last_modified: Option<httpdate::HttpDate>,
    vary_accept_encoding: bool,
) {
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(CACHE_CONTROL_NO_CACHE),
    );
    if let Some(etag) = etag.and_then(|v| HeaderValue::from_str(v).ok()) {
        headers.insert(header::ETAG, etag);
    }
    if let Some(lm) = last_modified.and_then(|d| HeaderValue::from_str(&d.to_string()).ok()) {
        headers.insert(header::LAST_MODIFIED, lm);
    }
    if vary_accept_encoding {
        headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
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
            .header(
                header::CACHE_CONTROL,
                HeaderValue::from_static(CACHE_CONTROL_NO_CACHE),
            )
            .body(Body::empty())
            .unwrap()),
        StaticLookup::Selected {
            file,
            file_len,
            mtime,
            content_type,
            representation,
            vary_accept_encoding,
        } => {
            let etag = mtime.map(|t| format_static_etag(t, file_len, representation));
            // RFC 9110 section 8.8.2.1: never emit a Last-Modified later than origination time.
            let last_modified = mtime
                .map(|t| t.min(SystemTime::now()))
                .and_then(system_time_to_http_date);

            if is_not_modified(headers, etag.as_deref(), last_modified) {
                drop(file);
                let mut response = Response::builder()
                    .status(StatusCode::NOT_MODIFIED)
                    .body(Body::empty())
                    .unwrap();
                apply_cache_headers(
                    response.headers_mut(),
                    etag.as_deref(),
                    last_modified,
                    vary_accept_encoding,
                );
                return Ok(response);
            }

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
            apply_cache_headers(
                response.headers_mut(),
                etag.as_deref(),
                last_modified,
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

    #[test]
    fn if_none_match_weak_comparison_edge_cases() {
        let check = |values: &[&[u8]]| {
            let mut headers = HeaderMap::new();
            for value in values {
                headers.append(
                    header::IF_NONE_MATCH,
                    HeaderValue::from_bytes(value).unwrap(),
                );
            }
            match_if_none_match(&headers, Some("W/\"abc-1\""))
        };

        assert_eq!(check(&[]), None);
        assert_eq!(check(&[b"*"]), Some(true));
        assert_eq!(check(&[b"\"other\", *"]), Some(false));
        assert_eq!(check(&[b"\"abc-1\""]), Some(true));
        assert_eq!(
            check(&[b"\"a,b\", \"x\\\\\", \"tag-\xff\", W/\"abc-1\""]),
            Some(true)
        );
        assert_eq!(check(&[b"w/\"abc-1\""]), Some(false));
        assert_eq!(check(&[b"\"other\"", b"W/\"abc-1\""]), Some(true));
    }

    #[test]
    fn system_time_to_http_date_guards_bounds() {
        use std::time::Duration;

        assert!(system_time_to_http_date(UNIX_EPOCH).is_some());
        assert!(system_time_to_http_date(UNIX_EPOCH - Duration::from_secs(1)).is_none());
        assert!(
            system_time_to_http_date(UNIX_EPOCH + Duration::from_secs(MAX_HTTP_DATE_SECS))
                .is_none()
        );
    }
}
