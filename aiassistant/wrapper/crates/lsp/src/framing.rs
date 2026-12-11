//! Strict `Content-Length: N\r\n\r\n<json>` Language Server Protocol stdio framing.

use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAX_LSP_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// Errors raised when reading or writing `Content-Length`-framed LSP messages.
#[derive(Debug, thiserror::Error)]
pub enum FramingError {
    /// Underlying stdio I/O error.
    #[error("LSP stdio I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON parse or serialization error.
    #[error("LSP JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// Header block lacked a valid `Content-Length` or exceeded maximum frame size.
    #[error("invalid LSP frame header: {0}")]
    InvalidHeader(String),
}

/// Reads one `Content-Length`-framed JSON-RPC 2.0 message from `reader`, returning
/// `Ok(None)` cleanly at EOF.
pub async fn read_lsp_message<R: AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Option<Value>, FramingError> {
    let mut content_length: Option<usize> = None;
    let mut saw_any_header = false;

    loop {
        let mut line = String::new();
        let bytes = reader.read_line(&mut line).await?;
        if bytes == 0 {
            if !saw_any_header {
                return Ok(None);
            }
            return Err(FramingError::InvalidHeader(
                "unexpected EOF inside LSP headers".to_string(),
            ));
        }

        if line == "\r\n" || line == "\n" {
            break;
        }
        saw_any_header = true;

        if let Some((name, val)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            let parsed = val.trim().parse::<usize>().map_err(|_| {
                FramingError::InvalidHeader(format!("invalid Content-Length value: {val:?}"))
            })?;
            content_length = Some(parsed);
        }
    }

    let len = content_length
        .ok_or_else(|| FramingError::InvalidHeader("missing Content-Length header".to_string()))?;
    if len > MAX_LSP_MESSAGE_BYTES {
        return Err(FramingError::InvalidHeader(format!(
            "Content-Length {len} exceeds maximum {MAX_LSP_MESSAGE_BYTES}"
        )));
    }

    let mut buf = vec![0_u8; len];
    reader.read_exact(&mut buf).await?;
    let value: Value = serde_json::from_slice(&buf)?;
    Ok(Some(value))
}

/// Serializes `payload` and writes it as a strict `Content-Length: N\r\n\r\n<json>`
/// LSP frame, flushing immediately.
pub async fn write_lsp_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    payload: &Value,
) -> Result<(), FramingError> {
    let bytes = serde_json::to_vec(payload)?;
    let header = format!("Content-Length: {}\r\n\r\n", bytes.len());
    writer.write_all(header.as_bytes()).await?;
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}
