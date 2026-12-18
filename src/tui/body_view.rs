use std::io::Read;

use flate2::read::{DeflateDecoder, GzDecoder, ZlibDecoder};

use crate::config::limits::{BINARY_PREVIEW_BYTES, MAX_DECOMPRESSED_BYTES};
use crate::record::{Body, BodyError, Header};

/// 可直接写为文本的正文呈现结果。
pub(crate) struct RenderedBody {
    pub content: String,
    pub binary: bool,
    pub notes: Vec<String>,
}

/// 经过 base64 与 Content-Encoding 解码、尚未进行文本渲染的正文。
pub(crate) struct DecodedPayload {
    pub bytes: Vec<u8>,
    pub notes: Vec<String>,
}

/// 解码捕获正文的 base64，并按 Content-Encoding 依次解压；解压失败时保留原始字节并记录说明。
pub(crate) fn decode_payload(body: &Body, headers: &[Header]) -> Result<DecodedPayload, BodyError> {
    let captured = body.decoded_bytes()?;
    let encodings = content_encodings(headers);
    let mut notes = Vec::new();
    let bytes = if encodings.is_empty() {
        captured
    } else {
        match decode_content_encodings(&captured, &encodings) {
            Ok(decoded) => decoded,
            Err(reason) => {
                notes.push(format!(
                    "Could not decode Content-Encoding ({reason}); showing captured bytes."
                ));
                captured
            }
        }
    };
    Ok(DecodedPayload { bytes, notes })
}

/// 根据 Content-Type、charset 和解码后的字节生成文本或二进制预览；无法识别时回退 UTF-8 或十六进制预览。
pub(crate) fn render(body: &Body, headers: &[Header]) -> Result<RenderedBody, BodyError> {
    let DecodedPayload { bytes, mut notes } = decode_payload(body, headers)?;

    let content_type = header_value(headers, "content-type");
    let charset = content_type.and_then(charset);
    match media_kind(content_type) {
        MediaKind::Binary => Ok(binary_preview(bytes, notes)),
        MediaKind::Text => {
            let text = decode_text(charset, &bytes, &mut notes);
            Ok(RenderedBody {
                content: text,
                binary: false,
                notes,
            })
        }
        MediaKind::Unknown => {
            if let Some(label) = charset {
                if let Some(encoding) = encoding_rs::Encoding::for_label(label.as_bytes()) {
                    let (decoded, _, had_errors) = encoding.decode(&bytes);
                    if had_errors {
                        notes.push(format!(
                            "Invalid {} byte sequences were replaced.",
                            encoding.name()
                        ));
                    }
                    return Ok(RenderedBody {
                        content: decoded.into_owned(),
                        binary: false,
                        notes,
                    });
                }
                notes.push(format!(
                    "Unknown charset `{label}`; falling back to UTF-8 or binary preview."
                ));
            }
            if !bytes.contains(&0)
                && let Ok(text) = std::str::from_utf8(&bytes)
            {
                return Ok(RenderedBody {
                    content: text.to_owned(),
                    binary: false,
                    notes,
                });
            }
            Ok(binary_preview(bytes, notes))
        }
    }
}

fn binary_preview(bytes: Vec<u8>, mut notes: Vec<String>) -> RenderedBody {
    let preview_len = bytes.len().min(BINARY_PREVIEW_BYTES);
    if bytes.len() > BINARY_PREVIEW_BYTES {
        notes.push(format!(
            "Binary preview shows the first {BINARY_PREVIEW_BYTES} of {} bytes.",
            bytes.len()
        ));
    }
    RenderedBody {
        content: hex_preview(&bytes[..preview_len]),
        binary: true,
        notes,
    }
}

/// 按 Content-Type 中的 charset 解码文本；字符集未知时回退到 UTF-8，并记录无效字节的替换说明。
fn decode_text(charset: Option<&str>, bytes: &[u8], notes: &mut Vec<String>) -> String {
    let encoding = match charset {
        Some(label) => match encoding_rs::Encoding::for_label(label.as_bytes()) {
            Some(encoding) => encoding,
            None => {
                notes.push(format!("Unknown charset `{label}`; falling back to UTF-8."));
                encoding_rs::UTF_8
            }
        },
        None => encoding_rs::UTF_8,
    };
    let (decoded, _, had_errors) = encoding.decode(bytes);
    if had_errors {
        notes.push(format!(
            "Invalid {} byte sequences were replaced.",
            encoding.name()
        ));
    }
    decoded.into_owned()
}

enum MediaKind {
    Text,
    Binary,
    Unknown,
}

/// 将 media type 归类为文本、二进制或未知，供渲染时选择文本解码或十六进制预览。
fn media_kind(content_type: Option<&str>) -> MediaKind {
    let Some(content_type) = content_type else {
        return MediaKind::Unknown;
    };
    let media_type = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if media_type.is_empty() {
        return MediaKind::Unknown;
    }
    if media_type.starts_with("text/")
        || matches!(
            media_type.as_str(),
            "application/json"
                | "application/xml"
                | "application/javascript"
                | "application/x-javascript"
                | "application/x-www-form-urlencoded"
                | "application/graphql"
                | "application/x-ndjson"
                | "application/yaml"
                | "application/x-yaml"
                | "application/toml"
                | "application/sql"
        )
        || media_type.ends_with("+json")
        || media_type.ends_with("+xml")
    {
        MediaKind::Text
    } else if media_type.starts_with("image/")
        || media_type.starts_with("audio/")
        || media_type.starts_with("video/")
        || media_type.starts_with("font/")
        || matches!(
            media_type.as_str(),
            "application/octet-stream"
                | "application/pdf"
                | "application/zip"
                | "application/gzip"
                | "application/x-gzip"
                | "application/x-tar"
                | "application/wasm"
        )
    {
        MediaKind::Binary
    } else {
        MediaKind::Unknown
    }
}

fn content_encodings(headers: &[Header]) -> Vec<String> {
    headers
        .iter()
        .filter(|header| header.name.eq_ignore_ascii_case("content-encoding"))
        .flat_map(|header| header.value.split(','))
        .map(str::trim)
        .filter(|coding| !coding.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

fn decode_content_encodings(bytes: &[u8], encodings: &[String]) -> Result<Vec<u8>, String> {
    let mut decoded = bytes.to_vec();
    for encoding in encodings.iter().rev() {
        if encoding == "identity" {
            continue;
        }
        decoded = decode_one(encoding, &decoded)?;
    }
    Ok(decoded)
}

fn decode_one(encoding: &str, bytes: &[u8]) -> Result<Vec<u8>, String> {
    match encoding {
        "gzip" | "x-gzip" => read_limited(GzDecoder::new(bytes), "gzip"),
        "deflate" => read_limited(ZlibDecoder::new(bytes), "deflate")
            .or_else(|_| read_limited(DeflateDecoder::new(bytes), "deflate")),
        "br" => read_limited(brotli::Decompressor::new(bytes, 4096), "brotli"),
        "zstd" => {
            let decoder = zstd::stream::read::Decoder::new(bytes)
                .map_err(|error| format!("zstd: {error}"))?;
            read_limited(decoder, "zstd")
        }
        other => Err(format!("unsupported Content-Encoding `{other}`")),
    }
}

fn read_limited<R: Read>(reader: R, label: &str) -> Result<Vec<u8>, String> {
    let mut limited = reader.take((MAX_DECOMPRESSED_BYTES as u64) + 1);
    let mut output = Vec::new();
    limited
        .read_to_end(&mut output)
        .map_err(|error| format!("{label}: {error}"))?;
    if output.len() > MAX_DECOMPRESSED_BYTES {
        return Err(format!(
            "{label}: decoded body exceeds {MAX_DECOMPRESSED_BYTES} bytes"
        ));
    }
    Ok(output)
}

fn header_value<'a>(headers: &'a [Header], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .rev()
        .find(|header| header.name.eq_ignore_ascii_case(name))
        .map(|header| header.value.as_str())
}

fn charset(content_type: &str) -> Option<&str> {
    content_type.split(';').skip(1).find_map(|parameter| {
        let (name, value) = parameter.split_once('=')?;
        if name.trim().eq_ignore_ascii_case("charset") {
            let value = value.trim();
            Some(value.trim_matches('"'))
        } else {
            None
        }
    })
}

/// 将字节格式化为每行 16 字节的十六进制预览，包含偏移量、十六进制列和 ASCII 侧栏。
fn hex_preview(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut output = String::new();
    for (offset, chunk) in bytes.chunks(16).enumerate() {
        let _ = write!(&mut output, "{:08x}  ", offset * 16);
        for index in 0..16 {
            if let Some(byte) = chunk.get(index) {
                let _ = write!(&mut output, "{byte:02x} ");
            } else {
                output.push_str("   ");
            }
        }
        output.push_str(" |");
        for byte in chunk {
            let character = if byte.is_ascii_graphic() || *byte == b' ' {
                char::from(*byte)
            } else {
                '.'
            };
            output.push(character);
        }
        output.push_str("|\n");
    }
    output
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use flate2::Compression;
    use flate2::write::{GzEncoder, ZlibEncoder};

    use super::*;

    fn header(name: &str, value: &str) -> Header {
        Header {
            name: name.to_owned(),
            value: value.to_owned(),
        }
    }

    fn body(bytes: &[u8]) -> Body {
        Body {
            data_base64: STANDARD.encode(bytes),
            captured_bytes: bytes.len() as u64,
            total_bytes: Some(bytes.len() as u64),
            truncated: false,
        }
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    fn zlib(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    fn brotli(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = brotli::CompressorWriter::new(Vec::new(), 4096, 5, 22);
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    fn gzip_body(bytes: &[u8]) -> Body {
        body(&gzip(bytes))
    }

    #[test]
    fn gzip_text_is_decoded() {
        let rendered = render(
            &gzip_body(b"hello gzip"),
            &[
                header("content-encoding", "gzip"),
                header("content-type", "text/plain; charset=utf-8"),
            ],
        )
        .unwrap();

        assert!(!rendered.binary);
        assert_eq!(rendered.content, "hello gzip");
        assert!(rendered.notes.is_empty());
    }

    #[test]
    fn zlib_and_raw_deflate_are_supported() {
        let compressed = zlib(b"hello deflate");
        let rendered =
            render(&body(&compressed), &[header("content-encoding", "deflate")]).unwrap();
        assert_eq!(rendered.content, "hello deflate");
    }

    #[test]
    fn brotli_and_zstd_are_supported() {
        let compressed = brotli(b"hello brotli");
        let rendered = render(&body(&compressed), &[header("content-encoding", "br")]).unwrap();
        assert_eq!(rendered.content, "hello brotli");

        let compressed = zstd::stream::encode_all(&b"hello zstd"[..], 0).unwrap();
        let rendered = render(&body(&compressed), &[header("content-encoding", "zstd")]).unwrap();
        assert_eq!(rendered.content, "hello zstd");
    }

    #[test]
    fn charset_is_used_for_text_bodies() {
        let rendered = render(
            &body(&[b'c', b'a', b'f', 0xe9]),
            &[header("content-type", "text/plain; charset=windows-1252")],
        )
        .unwrap();

        assert_eq!(rendered.content, "café");
    }

    #[test]
    fn binary_content_uses_a_bounded_hex_preview() {
        let mut bytes = vec![0_u8, 1, 2, 0xff];
        bytes.resize(BINARY_PREVIEW_BYTES + 10, b'x');
        let rendered = render(
            &body(&bytes),
            &[header("content-type", "application/octet-stream")],
        )
        .unwrap();

        assert!(rendered.binary);
        assert!(rendered.content.starts_with("00000000  00 01 02 ff"));
        assert_eq!(rendered.content.lines().count(), BINARY_PREVIEW_BYTES / 16);
        assert!(
            rendered
                .notes
                .iter()
                .any(|note| note.contains("Binary preview"))
        );
    }
}
