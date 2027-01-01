//! MCP transport decoding. Called only after origin, credentials and media type checks.
use super::{MAX_GZIP_COMPRESSED_BODY_BYTES, MAX_MCP_BODY_BYTES};
use crate::ApiError;
use axum::body::{to_bytes, Bytes};
use axum::extract::Request;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use flate2::write::MultiGzDecoder;
use http_body_util::BodyExt;
use std::io::{self, Write};

pub(super) enum ReadError {
    Invalid,
    TooLarge,
    Unsupported,
}

impl ReadError {
    pub(super) fn response(self, tools_hash: &str) -> Response {
        let mut response = match self {
            Self::Invalid => return super::mcp_parse_error_response(Some(tools_hash)),
            Self::TooLarge => ApiError::payload_too_large("request too large").into_response(),
            Self::Unsupported => {
                let mut response = ApiError::new(
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    "unsupported content-encoding",
                )
                .into_response();
                response.headers_mut().insert(
                    header::ACCEPT_ENCODING,
                    HeaderValue::from_static("gzip, identity"),
                );
                response
            }
        };
        super::attach_mcp_headers(&mut response, Some(tools_hash));
        response
    }
}

fn is_gzip(headers: &HeaderMap) -> Result<bool, ReadError> {
    let mut values = headers.get_all(header::CONTENT_ENCODING).iter();
    let Some(value) = values.next() else {
        return Ok(false);
    };
    // Accept only one coding. A second header and a comma list are equivalent.
    if values.next().is_some() {
        return Err(ReadError::Unsupported);
    }
    let coding = value.to_str().map_err(|_| ReadError::Unsupported)?.trim();
    if coding.eq_ignore_ascii_case("identity") {
        Ok(false)
    } else if coding.eq_ignore_ascii_case("gzip") || coding.eq_ignore_ascii_case("x-gzip") {
        Ok(true)
    } else {
        Err(ReadError::Unsupported)
    }
}

// Check before extending, including the final flush and across all gzip members.
// Never allocate from Content-Length or the untrusted gzip trailer.
#[derive(Default)]
struct Decoded(Vec<u8>);

impl Write for Decoded {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_MCP_BODY_BYTES - self.0.len() {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl From<io::Error> for ReadError {
    fn from(err: io::Error) -> Self {
        match err.kind() {
            io::ErrorKind::FileTooLarge => Self::TooLarge,
            _ => Self::Invalid,
        }
    }
}

pub(super) async fn read_json(request: Request) -> Result<serde_json::Value, ReadError> {
    // Keep the decoded buffer out of the (potentially long-lived) dispatch future.
    let bytes = read(request).await?;
    serde_json::from_slice(&bytes).map_err(|_| ReadError::Invalid)
}

async fn read(request: Request) -> Result<Bytes, ReadError> {
    if !is_gzip(request.headers())? {
        return to_bytes(request.into_body(), MAX_MCP_BODY_BYTES)
            .await
            .map_err(|_| ReadError::TooLarge);
    }

    if request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok()?.parse::<u64>().ok())
        .is_some_and(|len| len > MAX_GZIP_COMPRESSED_BODY_BYTES as u64)
    {
        return Err(ReadError::TooLarge);
    }
    let mut body = request.into_body();
    let mut remaining = MAX_GZIP_COMPRESSED_BODY_BYTES;
    let mut decoder = MultiGzDecoder::new(Decoded::default());
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame.map_err(|_| ReadError::Invalid)?.into_data() else {
            continue;
        };
        remaining = remaining
            .checked_sub(data.len())
            .ok_or(ReadError::TooLarge)?;
        // Bound the work between yield points even for one large HTTP frame.
        for chunk in data.chunks(8192) {
            decoder.write_all(chunk)?;
            tokio::task::consume_budget().await;
        }
        // Apply the output limit to bytes still buffered by flate2 before
        // polling for another frame (which may never arrive).
        decoder.flush()?;
    }
    // Validate every trailer (including CRC and length) before dispatching JSON.
    let decoded = decoder.finish()?;
    Ok(decoded.0.into())
}
