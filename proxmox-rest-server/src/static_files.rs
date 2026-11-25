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

fn extension_to_content_type(filename: &Path) -> (&'static str, bool) {
    if let Some(ext) = filename.extension().and_then(|osstr| osstr.to_str()) {
        return match ext {
            "css" => ("text/css", false),
            "html" => ("text/html", false),
            "js" => ("application/javascript", false),
            "json" => ("application/json", false),
            "map" => ("application/json", false),
            "png" => ("image/png", true),
            "ico" => ("image/x-icon", true),
            "gif" => ("image/gif", true),
            "svg" => ("image/svg+xml", false),
            "jar" => ("application/java-archive", true),
            "woff" => ("application/font-woff", true),
            "woff2" => ("application/font-woff2", true),
            "ttf" => ("application/font-snft", true),
            "pdf" => ("application/pdf", true),
            "epub" => ("application/epub+zip", true),
            "mp3" => ("audio/mpeg", true),
            "oga" => ("audio/ogg", true),
            "tgz" => ("application/x-compressed-tar", true),
            "wasm" => ("application/wasm", true),
            _ => ("application/octet-stream", false),
        };
    }

    ("application/octet-stream", false)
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

    let (content_type, nocomp) = extension_to_content_type(&filename);
    let compression = if nocomp { None } else { compression };

    let file = File::open(filename).await.map_err(|err| {
        http_err!(
            BAD_REQUEST,
            "File open failed for '{}': {}",
            components.join("/"),
            err.kind()
        )
    })?;

    if metadata.len() < CHUNK_SIZE_LIMIT {
        simple_static_file_download(file, content_type, compression).await
    } else {
        chunked_static_file_download(file, content_type, compression).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_types_are_derived_from_the_file_extension() {
        for (file, content_type, no_compression) in [
            ("index.html", "text/html", false),
            ("app.js", "application/javascript", false),
            ("logo.png", "image/png", true),
            ("font.woff2", "application/font-woff2", true),
            ("archive", "application/octet-stream", false),
            ("unknown.xyz", "application/octet-stream", false),
        ] {
            assert_eq!(
                extension_to_content_type(Path::new(file)),
                (content_type, no_compression),
                "failed for {file}"
            );
        }
    }
}
