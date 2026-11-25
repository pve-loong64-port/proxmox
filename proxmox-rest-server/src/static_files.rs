use std::io;
use std::path::{Path, PathBuf};

use anyhow::Error;
use hyper::header;
use hyper::{Response, StatusCode};
use tokio::fs::File;

use proxmox_async::stream::AsyncReaderStream;
use proxmox_compression::DeflateEncoder;
use proxmox_http::Body;
use proxmox_router::{http_bail, http_err};

use crate::CompressionMethod;

const CHUNK_SIZE_LIMIT: u64 = 32 * 1024;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum AssetCompression {
    /// Already compressed or incompressible; serve verbatim.
    None,
    /// Worth compressing on the fly when the client accepts deflate.
    Live,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct AssetPolicy {
    content_type: &'static str,
    compression: AssetCompression,
}

fn asset_policy(filename: &Path) -> AssetPolicy {
    use AssetCompression::{Live, None};

    let ext = filename
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase);

    let (content_type, compression) = match ext.as_deref() {
        Some("css") => ("text/css", Live),
        Some("html") => ("text/html", Live),
        Some("js" | "mjs") => ("application/javascript", Live),
        Some("json" | "map") => ("application/json", Live),
        Some("xml") => ("application/xml", Live),
        Some("svg") => ("image/svg+xml", Live),
        Some("wasm") => ("application/wasm", None),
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
        _ => ("application/octet-stream", Live),
    };

    AssetPolicy {
        content_type,
        compression,
    }
}

async fn simple_static_file_download(
    mut file: File,
    content_type: &'static str,
    compression: Option<CompressionMethod>,
) -> Result<Response<Body>, Error> {
    use tokio::io::AsyncReadExt;

    let mut data: Vec<u8> = Vec::new();

    let mut response = match compression {
        Some(CompressionMethod::Deflate) => {
            let mut enc = DeflateEncoder::builder(data).zlib(true).build();
            enc.compress_vec(&mut file, CHUNK_SIZE_LIMIT as usize)
                .await?;
            let mut response = Response::new(enc.into_inner().into());
            response.headers_mut().insert(
                header::CONTENT_ENCODING,
                CompressionMethod::Deflate.content_encoding(),
            );
            response
        }
        None => {
            file.read_to_end(&mut data)
                .await
                .map_err(|err| http_err!(BAD_REQUEST, "File read failed: {}", err))?;
            Response::new(data.into())
        }
    };

    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static(content_type),
    );

    Ok(response)
}

async fn chunked_static_file_download(
    file: File,
    content_type: &'static str,
    compression: Option<CompressionMethod>,
) -> Result<Response<Body>, Error> {
    let mut resp = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type);

    let body = match compression {
        Some(CompressionMethod::Deflate) => {
            resp = resp.header(
                header::CONTENT_ENCODING,
                CompressionMethod::Deflate.content_encoding(),
            );
            Body::wrap_stream(
                DeflateEncoder::builder(AsyncReaderStream::new(file))
                    .zlib(true)
                    .build(),
            )
        }
        None => Body::wrap_stream(AsyncReaderStream::new(file)),
    };

    Ok(resp.body(body).unwrap())
}

pub(crate) async fn handle_static_file_download(
    components: &[&str],
    filename: PathBuf,
    compression: Option<CompressionMethod>,
) -> Result<Response<Body>, Error> {
    let metadata = match tokio::fs::metadata(filename.clone()).await {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            http_bail!(NOT_FOUND, "no such file: '{}'", components.join("/"))
        }
        Err(err) => http_bail!(
            BAD_REQUEST,
            "File access problem on '{}': {}",
            components.join("/"),
            err.kind()
        ),
    };

    let policy = asset_policy(&filename);
    let compression = match policy.compression {
        AssetCompression::Live => compression,
        AssetCompression::None => None,
    };

    let file = File::open(filename).await.map_err(|err| {
        http_err!(
            BAD_REQUEST,
            "File open failed for '{}': {}",
            components.join("/"),
            err.kind()
        )
    })?;

    if metadata.len() < CHUNK_SIZE_LIMIT {
        simple_static_file_download(file, policy.content_type, compression).await
    } else {
        chunked_static_file_download(file, policy.content_type, compression).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_policy_handles_extensions_and_precompressed_formats() {
        use AssetCompression::{Live, None};

        for (file, content_type, compression) in [
            ("index.html", "text/html", Live),
            ("app.MJS", "application/javascript", Live),
            ("feed.xml", "application/xml", Live),
            ("logo.PNG", "image/png", None),
            ("font.woff2", "application/font-woff2", None),
            ("bundle.wasm", "application/wasm", None),
            ("bundle.WASM.GZ", "application/gzip", None),
            ("bundle.wasm.br", "application/octet-stream", None),
            ("archive.tar.zst", "application/zstd", None),
            ("archive.tar", "application/octet-stream", Live),
            ("archive", "application/octet-stream", Live),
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
