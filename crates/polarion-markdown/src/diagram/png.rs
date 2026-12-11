//! PNG diagrams: the source in an `iTXt` chunk, and the chunk structure checked on the way.
//!
//! The chunk has the keyword [`KEYWORD`], no compression, no language tag and no translated
//! keyword, and the text `<language>\n<source>` (UTF-8); it goes right before `IEND`. Every text
//! chunk (`tEXt`, `zTXt`, `iTXt`) with that keyword the renderer wrote is removed first, so the
//! one there is ours. A small chunk walker with CRC-32, no dependencies; nothing is decoded.

use super::{DiagramSource, is_diagram_language};

/// The PNG signature, the first 8 bytes of every PNG.
pub const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];

/// The keyword of the `iTXt` chunk holding the source.
pub const KEYWORD: &str = "polarion-rs:diagram";

/// A chunk length PNG allows at most (2^31 - 1).
const MAX_LENGTH: u32 = 0x7fff_ffff;

/// Why bytes are not a PNG the chunk walker accepts.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct PngError(String);

/// A chunk: its type, its data and where it is (from the length field to after the CRC).
#[derive(Debug)]
struct Chunk<'a> {
    kind: [u8; 4],
    data: &'a [u8],
    start: usize,
    end: usize,
}

/// The chunks of a PNG, checked: the signature; every chunk complete, with a length of at most
/// 2^31 - 1, a type of four ASCII letters and a matching CRC; `IHDR` (13 bytes) first, `IEND`
/// (empty) last and once, nothing after it.
fn chunks(png: &[u8]) -> Result<Vec<Chunk<'_>>, PngError> {
    if !png.starts_with(&SIGNATURE) {
        return Err(PngError("not a PNG: the signature is missing".to_owned()));
    }
    let mut chunks = Vec::new();
    let mut at = SIGNATURE.len();
    while at < png.len() {
        let rest = &png[at..];
        if rest.len() < 12 {
            return Err(PngError(format!("the chunk at byte {at} is truncated")));
        }
        let length = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]);
        if length > MAX_LENGTH {
            return Err(PngError(format!(
                "the chunk at byte {at} claims {length} bytes, more than PNG allows"
            )));
        }
        let length = length as usize;
        let kind = [rest[4], rest[5], rest[6], rest[7]];
        if !kind.iter().all(u8::is_ascii_alphabetic) {
            return Err(PngError(format!(
                "the chunk at byte {at} has an invalid type"
            )));
        }
        if rest.len() - 12 < length {
            return Err(PngError(format!("the chunk at byte {at} is truncated")));
        }
        let data = &rest[8..8 + length];
        let stored = u32::from_be_bytes([
            rest[8 + length],
            rest[9 + length],
            rest[10 + length],
            rest[11 + length],
        ]);
        if crc32(&[&kind, data]) != stored {
            return Err(PngError(format!(
                "the {} chunk at byte {at} has a wrong CRC",
                String::from_utf8_lossy(&kind)
            )));
        }
        let end = at + 12 + length;
        if chunks.is_empty() && (&kind != b"IHDR" || length != 13) {
            return Err(PngError("the first chunk is not a 13-byte IHDR".to_owned()));
        }
        chunks.push(Chunk {
            kind,
            data,
            start: at,
            end,
        });
        at = end;
        if &kind == b"IEND" {
            if length != 0 {
                return Err(PngError("the IEND chunk is not empty".to_owned()));
            }
            if at != png.len() {
                return Err(PngError(format!(
                    "{} bytes after the IEND chunk",
                    png.len() - at
                )));
            }
            return Ok(chunks);
        }
    }
    Err(PngError("the IEND chunk is missing".to_owned()))
}

/// The width and height of a PNG whose chunk structure is valid: the signature; every chunk
/// complete, with a length of at most 2^31 - 1, a type of four ASCII letters and a matching CRC;
/// `IHDR` (13 bytes) first, `IEND` (empty) last and once, nothing after it. Width and height are
/// each at least 1 and at most 2^31 - 1, as PNG allows. Nothing is decoded: a valid structure
/// can still hold image data a viewer refuses.
pub fn dimensions(png: &[u8]) -> Result<(u32, u32), PngError> {
    let chunks = chunks(png)?;
    let header = chunks[0].data;
    let width = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
    let height = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
    if width == 0 || height == 0 || width > MAX_LENGTH || height > MAX_LENGTH {
        return Err(PngError(format!(
            "the image size {width} × {height} is not one PNG allows"
        )));
    }
    Ok((width, height))
}

/// The PNG with `source` in an `iTXt` chunk right before `IEND`, and without the text chunks of
/// our keyword it had. A NUL in the language or source (which [`crate::mermaid::normalize`] never
/// leaves) becomes U+FFFD. Fails when the chunk structure is not valid ([`dimensions`]).
pub fn embed_source(png: &[u8], language: &str, source: &str) -> Result<Vec<u8>, PngError> {
    let chunks = chunks(png)?;
    let text = format!("{language}\n{source}").replace('\0', "\u{FFFD}");
    let mut data = Vec::with_capacity(KEYWORD.len() + 5 + text.len());
    data.extend_from_slice(KEYWORD.as_bytes());
    // Keyword end, no compression (flag and method), no language tag, no translated keyword.
    data.extend_from_slice(&[0, 0, 0, 0, 0]);
    data.extend_from_slice(text.as_bytes());
    let length = u32::try_from(data.len())
        .ok()
        .filter(|&length| length <= MAX_LENGTH)
        .ok_or_else(|| PngError("the source is too large for a PNG chunk".to_owned()))?;
    let mut out = Vec::with_capacity(png.len() + data.len() + 12);
    out.extend_from_slice(&SIGNATURE);
    for chunk in &chunks {
        if is_ours(chunk) {
            continue;
        }
        if &chunk.kind == b"IEND" {
            out.extend_from_slice(&length.to_be_bytes());
            out.extend_from_slice(b"iTXt");
            out.extend_from_slice(&data);
            out.extend_from_slice(&crc32(&[b"iTXt", &data]).to_be_bytes());
        }
        out.extend_from_slice(&png[chunk.start..chunk.end]);
    }
    Ok(out)
}

/// The PNG without the text chunks of our keyword (`tEXt`, `zTXt`, `iTXt`). Fails when the
/// chunk structure is not valid ([`dimensions`]).
pub fn strip_source(png: &[u8]) -> Result<Vec<u8>, PngError> {
    let chunks = chunks(png)?;
    let mut out = Vec::with_capacity(png.len());
    out.extend_from_slice(&SIGNATURE);
    for chunk in chunks.iter().filter(|chunk| !is_ours(chunk)) {
        out.extend_from_slice(&png[chunk.start..chunk.end]);
    }
    Ok(out)
}

/// The source embedded by [`embed_source`] and its language: the first uncompressed `iTXt`
/// chunk of our keyword, in a PNG whose chunk structure is valid, whose text is UTF-8 and starts
/// with `mermaid` or a language a kind may have ([`super::DiagramKind::new`]) and a line break.
pub fn source_of(png: &[u8]) -> Option<DiagramSource> {
    let chunks = chunks(png).ok()?;
    let chunk = chunks
        .iter()
        .find(|chunk| &chunk.kind == b"iTXt" && is_ours(chunk))?;
    let rest = &chunk.data[KEYWORD.len() + 1..];
    // Compression flag and method: uncompressed only.
    let rest = rest.strip_prefix(&[0, 0])?;
    let tag_end = rest.iter().position(|&b| b == 0)?;
    let rest = &rest[tag_end + 1..];
    let translated_end = rest.iter().position(|&b| b == 0)?;
    let text = std::str::from_utf8(&rest[translated_end + 1..]).ok()?;
    let (language, source) = text.split_once('\n')?;
    is_diagram_language(language).then(|| DiagramSource::new(language, source))
}

/// Whether a chunk is a text chunk of our keyword.
fn is_ours(chunk: &Chunk<'_>) -> bool {
    matches!(&chunk.kind, b"tEXt" | b"zTXt" | b"iTXt")
        && chunk.data.len() > KEYWORD.len()
        && chunk.data.starts_with(KEYWORD.as_bytes())
        && chunk.data[KEYWORD.len()] == 0
}

/// CRC-32 (ISO 3309, as PNG uses it) of the concatenated parts.
fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for part in parts {
        for &byte in *part {
            crc = CRC_TABLE[((crc ^ u32::from(byte)) & 0xff) as usize] ^ (crc >> 8);
        }
    }
    crc ^ 0xffff_ffff
}

/// The CRC-32 table of the polynomial 0xEDB88320.
const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[n] = c;
        n += 1;
    }
    table
};

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A chunk with its length and CRC.
    fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = (data.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&crc32(&[kind, data]).to_be_bytes());
        out
    }

    /// A PNG of these chunks between a 3 × 2 `IHDR` and `IEND`.
    fn png_of(middle: &[Vec<u8>]) -> Vec<u8> {
        let mut header = Vec::new();
        header.extend_from_slice(&3u32.to_be_bytes());
        header.extend_from_slice(&2u32.to_be_bytes());
        header.extend_from_slice(&[8, 6, 0, 0, 0]);
        let mut out = SIGNATURE.to_vec();
        out.extend(chunk(b"IHDR", &header));
        for c in middle {
            out.extend_from_slice(c);
        }
        out.extend(chunk(b"IEND", &[]));
        out
    }

    /// A small PNG (the image data is not decoded, so any bytes do).
    pub(in crate::diagram) fn tiny() -> Vec<u8> {
        png_of(&[chunk(b"IDAT", b"pixels")])
    }

    #[test]
    fn crc_of_known_values() {
        assert_eq!(crc32(&[b"123456789"]), 0xcbf4_3926);
        assert_eq!(crc32(&[b"IEND"]), 0xae42_6082);
        assert_eq!(crc32(&[b"1234", b"56789"]), 0xcbf4_3926);
    }

    #[test]
    fn the_source_goes_before_iend_and_comes_back() {
        let png = tiny();
        assert_eq!(dimensions(&png), Ok((3, 2)));
        assert_eq!(source_of(&png), None);
        let source = "@startuml\nA -> B: «ü» \u{0}\n@enduml";
        let with = embed_source(&png, "plantuml", source).unwrap();
        let itxt = {
            let mut data = format!("{KEYWORD}\0\0\0\0\0plantuml\n").into_bytes();
            data.extend_from_slice("@startuml\nA -> B: «ü» \u{FFFD}\n@enduml".as_bytes());
            chunk(b"iTXt", &data)
        };
        let iend = png.len() - 12;
        assert_eq!(with, [&png[..iend], &itxt, &png[iend..]].concat());
        assert_eq!(dimensions(&with), Ok((3, 2)));
        assert_eq!(
            source_of(&with),
            Some(DiagramSource::new(
                "plantuml",
                "@startuml\nA -> B: «ü» \u{FFFD}\n@enduml"
            ))
        );
        // Embedding again replaces it; stripping removes it.
        let again = embed_source(&with, "plantuml", "other").unwrap();
        assert_eq!(again, embed_source(&png, "plantuml", "other").unwrap());
        assert_eq!(strip_source(&again).unwrap(), png);
        assert_eq!(strip_source(&png).unwrap(), png);
        assert_eq!(
            source_of(&embed_source(&png, crate::diagram::MERMAID, "").unwrap()),
            Some(DiagramSource::mermaid(""))
        );
    }

    /// Text chunks of our keyword from the renderer are dropped; other text chunks stay.
    #[test]
    fn spoofed_chunks_are_replaced() {
        let spoof =
            |kind: &[u8; 4], text: &str| chunk(kind, format!("{KEYWORD}\0{text}").as_bytes());
        let other = chunk(b"tEXt", b"Software\0d2");
        let png = png_of(&[
            spoof(b"tEXt", "d2\nfake"),
            other.clone(),
            spoof(b"zTXt", "\0xx"),
            spoof(b"iTXt", "\0\0\0\0d2\nfake"),
            chunk(b"IDAT", b"pixels"),
        ]);
        assert_eq!(
            source_of(&png),
            Some(DiagramSource::new("d2", "fake")),
            "the renderer's chunk reads like ours"
        );
        let with = embed_source(&png, "d2", "real").unwrap();
        assert_eq!(source_of(&with), Some(DiagramSource::new("d2", "real")));
        assert_eq!(
            strip_source(&with).unwrap(),
            png_of(&[other, chunk(b"IDAT", b"pixels")])
        );
    }

    #[test]
    fn foreign_or_odd_text_chunks_are_no_source() {
        for data in [
            // Compressed.
            format!("{KEYWORD}\0\u{1}\0\0\0d2\nx").into_bytes(),
            // No line break after the language, or no valid language.
            format!("{KEYWORD}\0\0\0\0\0d2").into_bytes(),
            format!("{KEYWORD}\0\0\0\0\0D 2\nx").into_bytes(),
            format!("{KEYWORD}\0\0\0\0\0\nx").into_bytes(),
            format!("{KEYWORD}\0\0\0\0\0math\nx").into_bytes(),
            // Not UTF-8.
            [format!("{KEYWORD}\0\0\0\0\0d2\n").as_bytes(), &[0xff]].concat(),
            // Another keyword, or ours as a prefix.
            b"Comment\0\0\0\0\0d2\nx".to_vec(),
            format!("{KEYWORD}x\0\0\0\0\0d2\nx").into_bytes(),
            // Truncated fields.
            format!("{KEYWORD}\0\0\0").into_bytes(),
        ] {
            let png = png_of(&[chunk(b"iTXt", &data)]);
            assert_eq!(
                source_of(&png),
                None,
                "{:?}",
                String::from_utf8_lossy(&data)
            );
        }
        let language_tag = png_of(&[chunk(
            b"iTXt",
            format!("{KEYWORD}\0\0\0en\0Diagram\0d2\nx").as_bytes(),
        )]);
        assert_eq!(
            source_of(&language_tag),
            Some(DiagramSource::new("d2", "x"))
        );
    }

    #[test]
    fn broken_pngs_are_refused() {
        let png = tiny();
        let mut wrong_crc = png.clone();
        let last = wrong_crc.len() - 1;
        wrong_crc[last] ^= 1;
        let mut wrong_type = png.clone();
        wrong_type[SIGNATURE.len() + 4] = b'1';
        let mut huge = png.clone();
        huge[SIGNATURE.len()..SIGNATURE.len() + 4].copy_from_slice(&0x8000_0000u32.to_be_bytes());
        let zero_size = {
            let mut header = vec![0; 8];
            header.extend_from_slice(&[8, 6, 0, 0, 0]);
            [
                SIGNATURE.to_vec(),
                chunk(b"IHDR", &header),
                chunk(b"IEND", &[]),
            ]
            .concat()
        };
        for (bytes, why) in [
            (Vec::new(), "signature"),
            (b"<svg/>".to_vec(), "signature"),
            (SIGNATURE.to_vec(), "IEND chunk is missing"),
            (png[..png.len() - 1].to_vec(), "truncated"),
            (png[..png.len() - 12].to_vec(), "IEND chunk is missing"),
            (
                [png.clone(), vec![0]].concat(),
                "1 bytes after the IEND chunk",
            ),
            (wrong_crc, "wrong CRC"),
            (wrong_type, "invalid type"),
            (huge, "more than PNG allows"),
            (
                [
                    SIGNATURE.to_vec(),
                    chunk(b"IDAT", b"x"),
                    chunk(b"IEND", &[]),
                ]
                .concat(),
                "13-byte IHDR",
            ),
            (
                [
                    SIGNATURE.to_vec(),
                    chunk(b"IHDR", b"short"),
                    chunk(b"IEND", &[]),
                ]
                .concat(),
                "13-byte IHDR",
            ),
            (
                [&png[..png.len() - 12], &chunk(b"IEND", b"x")[..]].concat(),
                "IEND chunk is not empty",
            ),
        ] {
            let found = dimensions(&bytes).expect_err(why);
            assert!(found.0.contains(why), "{why}: {found}");
            assert_eq!(embed_source(&bytes, "d2", "x").err(), Some(found.clone()));
            assert_eq!(strip_source(&bytes).err(), Some(found));
            assert_eq!(source_of(&bytes), None);
        }
        assert!(
            dimensions(&zero_size)
                .unwrap_err()
                .0
                .contains("not one PNG allows")
        );
    }
}
