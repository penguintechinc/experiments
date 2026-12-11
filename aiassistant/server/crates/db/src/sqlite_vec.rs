//! Pure-Rust SQLite helpers for local single-user mode: little-endian `f32`
//! embedding BLOB serialization, SIMD-friendly cosine similarity, JSON array
//! encoding, RFC3339 timestamp formatting/parsing, and safe FTS5 query building.

use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

/// Encodes a 768-dim `f32` vector into a compact little-endian byte vector (`3072` bytes).
pub fn encode_embedding_blob(vec: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(vec.len() * 4);
    for &v in vec {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// Decodes a little-endian `f32` byte slice back into `Vec<f32>`.
pub fn decode_embedding_blob(bytes: &[u8]) -> Option<Vec<f32>> {
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4);
    let (chunks, _) = bytes.as_chunks::<4>();
    for &chunk in chunks {
        out.push(f32::from_le_bytes(chunk));
    }
    Some(out)
}

/// Computes exact cosine similarity (`[-1.0, 1.0]`) between two equal-length vectors.
/// Returns `0.0` for mismatched lengths or zero-norm vectors.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0_f64;
    let mut norm_a = 0.0_f64;
    let mut norm_b = 0.0_f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let xf = f64::from(x);
        let yf = f64::from(y);
        dot += xf * yf;
        norm_a += xf * xf;
        norm_b += yf * yf;
    }
    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom <= f64::EPSILON {
        0.0
    } else {
        (dot / denom).clamp(-1.0, 1.0)
    }
}

/// Formats the current UTC timestamp as RFC3339 for SQLite `TEXT` columns.
pub fn sqlite_now_rfc3339() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string())
}

/// Parses an RFC3339 or SQLite `YYYY-MM-DD HH:MM:SS` timestamp string into [`OffsetDateTime`].
pub fn parse_sqlite_ts(raw: &str) -> OffsetDateTime {
    let trimmed = raw.trim();
    if let Ok(ts) = OffsetDateTime::parse(trimmed, &Rfc3339) {
        return ts;
    }
    // Fallback for SQLite `CURRENT_TIMESTAMP` format `YYYY-MM-DD HH:MM:SS`
    let normalized = format!("{}Z", trimmed.replace(' ', "T"));
    OffsetDateTime::parse(&normalized, &Rfc3339).unwrap_or(OffsetDateTime::UNIX_EPOCH)
}

/// Parses a UUID string stored in SQLite `TEXT` columns.
pub fn parse_sqlite_uuid(raw: &str) -> Result<Uuid, crate::error::DbError> {
    Uuid::parse_str(raw.trim()).map_err(|err| {
        crate::error::DbError::InvalidInput(format!("invalid SQLite UUID {raw:?}: {err}"))
    })
}

/// Encodes a slice of strings as a JSON array for SQLite `TEXT` columns.
pub fn encode_string_array(items: &[String]) -> String {
    serde_json::to_string(items).unwrap_or_else(|_| "[]".to_string())
}

/// Decodes a JSON string array from a SQLite `TEXT` column.
pub fn decode_string_array(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(raw).unwrap_or_default()
}

/// Builds a safe FTS5 `OR` query string from free-form user text, stripping FTS5
/// operators and punctuation so arbitrary prompts never trigger syntax errors.
pub fn build_fts5_query(query_text: &str) -> String {
    let tokens: Vec<String> = query_text
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .map(str::trim)
        .filter(|tok| tok.len() >= 2)
        .filter(|tok| {
            !matches!(
                tok.to_ascii_uppercase().as_str(),
                "AND" | "OR" | "NOT" | "NEAR"
            )
        })
        .take(16)
        .map(|tok| format!("\"{}\"", tok.replace('"', "")))
        .collect();
    tokens.join(" OR ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedding_blob_roundtrips_and_cosine_is_exact() {
        let a = vec![1.0_f32, 0.0, 0.0, 0.0];
        let b = vec![1.0_f32, 0.0, 0.0, 0.0];
        let c = vec![0.0_f32, 1.0, 0.0, 0.0];
        let blob = encode_embedding_blob(&a);
        assert_eq!(blob.len(), 16);
        assert_eq!(decode_embedding_blob(&blob).as_deref(), Some(a.as_slice()));
        assert!((cosine_similarity(&a, &b) - 1.0).abs() < 1e-9);
        assert!(cosine_similarity(&a, &c).abs() < 1e-9);
    }

    #[test]
    fn fts5_query_sanitizes_punctuation_and_operators() {
        let q = build_fts5_query("rust (pgvector) AND NOT \"sqlite-vec\"!");
        assert_eq!(q, "\"rust\" OR \"pgvector\" OR \"sqlite-vec\"");
        assert!(build_fts5_query("!!!").is_empty());
    }
}
