//! Inline media in the canonical IR.
//!
//! Tool results that mix text and images use one canonical shape everywhere:
//! an array of `{"type":"text","text"}` / `{"type":"image","source":{"type":
//! "base64","media_type","data"}}` parts. Readers convert into it, writers
//! convert out of it, and everything that only wants text goes through
//! [`crate::ir::tool_output_text`], which labels images instead of leaking
//! base64 into token estimates, search indexes, and briefs.

use base64::Engine;
use serde_json::{json, Value};

/// Enough of a file to find its dimensions, even behind a large EXIF/ICC block.
const HEADER_BASE64_CHARS: usize = 256 * 1024;

pub fn text_part(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

pub fn image_part(media_type: &str, data: &str) -> Value {
    json!({
        "type": "image",
        "source": { "type": "base64", "media_type": media_type, "data": data },
    })
}

/// `(media_type, base64 data)` when `part` is an inline base64 image.
pub fn image_of(part: &Value) -> Option<(&str, &str)> {
    if part["type"] != "image" || part["source"]["type"] != "base64" {
        return None;
    }
    Some((
        part["source"]["media_type"].as_str()?,
        part["source"]["data"].as_str()?,
    ))
}

/// The canonical parts of a tool output, or None when the output is anything
/// else (a plain string, structured JSON, an array with foreign entries).
pub fn content_parts(output: &Value) -> Option<&Vec<Value>> {
    let parts = output.as_array()?;
    let canonical = !parts.is_empty()
        && parts.iter().all(|p| match p["type"].as_str() {
            Some("text") => p["text"].is_string(),
            Some("image") => image_of(p).is_some(),
            _ => false,
        });
    canonical.then_some(parts)
}

/// `data:image/png;base64,AAAA` -> `("image/png", "AAAA")`.
pub fn parse_data_url(url: &str) -> Option<(&str, &str)> {
    let (head, data) = url.strip_prefix("data:")?.split_once(',')?;
    Some((head.strip_suffix(";base64")?, data))
}

/// Decoded size in bytes of a base64 payload.
pub fn decoded_len(data: &str) -> usize {
    data.trim_end_matches('=').len() * 3 / 4
}

/// Pixel dimensions, read from the file header (PNG, JPEG, GIF).
pub fn dimensions(data: &str) -> Option<(u32, u32)> {
    let end = data.len().min(HEADER_BASE64_CHARS) & !3;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data.get(..end)?)
        .ok()?;
    let be16 = |i: usize| {
        Some(u32::from(u16::from_be_bytes(
            bytes.get(i..i + 2)?.try_into().ok()?,
        )))
    };
    let le16 = |i: usize| {
        Some(u32::from(u16::from_le_bytes(
            bytes.get(i..i + 2)?.try_into().ok()?,
        )))
    };
    let be32 = |i: usize| Some(u32::from_be_bytes(bytes.get(i..i + 4)?.try_into().ok()?));

    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some((be32(16)?, be32(20)?));
    }
    if bytes.starts_with(b"GIF8") {
        return Some((le16(6)?, le16(8)?));
    }
    if bytes.starts_with(&[0xFF, 0xD8]) {
        let mut i = 2;
        loop {
            if *bytes.get(i)? != 0xFF {
                return None;
            }
            match *bytes.get(i + 1)? {
                0xFF => i += 1, // fill byte
                // SOF0..SOF15, minus DHT (C4), JPG (C8) and DAC (CC)
                m @ 0xC0..=0xCF if !matches!(m, 0xC4 | 0xC8 | 0xCC) => {
                    return Some((be16(i + 7)?, be16(i + 5)?));
                }
                _ => i += 2 + be16(i + 2)? as usize,
            }
        }
    }
    None
}

/// What stands in for an image wherever only text fits.
pub fn label(media_type: &str, data: &str) -> String {
    let size = decoded_len(data) as f64 / (1024.0 * 1024.0);
    match dimensions(data) {
        Some((w, h)) => format!("[{media_type} {w}x{h}, {size:.1} MB]"),
        None => format!("[{media_type}, {size:.1} MB]"),
    }
}

/// Rough vision-token cost: 28px patches, capped at the high-resolution tier.
pub fn estimate_tokens(data: &str) -> u64 {
    const MAX: u64 = 4_784;
    match dimensions(data) {
        Some((w, h)) => (u64::from(w).div_ceil(28) * u64::from(h).div_ceil(28)).min(MAX),
        None => 1_600,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub const PNG_1X1: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

    fn encode(bytes: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    #[test]
    fn reads_dimensions_from_headers() {
        assert_eq!(dimensions(PNG_1X1), Some((1, 1)));

        // SOI, an APP0 segment to skip, then SOF0 with height 0x0102, width 0x0304.
        let jpeg = [
            0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0xAA, 0xBB, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x01,
            0x02, 0x03, 0x04, 0x01,
        ];
        assert_eq!(dimensions(&encode(&jpeg)), Some((0x0304, 0x0102)));

        assert_eq!(dimensions(&encode(b"not an image at all")), None);
        assert_eq!(dimensions(""), None);
        // Truncated right after the JPEG magic: no panic, no answer.
        assert_eq!(dimensions(&encode(&[0xFF, 0xD8, 0xFF])), None);
    }

    #[test]
    fn data_urls_split_into_type_and_payload() {
        assert_eq!(
            parse_data_url("data:image/png;base64,QUJD"),
            Some(("image/png", "QUJD"))
        );
        assert_eq!(parse_data_url("https://example.com/a.png"), None);
        assert_eq!(parse_data_url("data:text/plain,hello"), None);
    }

    #[test]
    fn only_text_and_image_arrays_are_canonical() {
        let mixed = json!([text_part("a"), image_part("image/png", PNG_1X1)]);
        assert_eq!(content_parts(&mixed).unwrap().len(), 2);
        assert!(content_parts(&json!([])).is_none());
        assert!(content_parts(&json!("text")).is_none());
        assert!(content_parts(&json!([{ "type": "resource", "uri": "x" }])).is_none());
    }
}
