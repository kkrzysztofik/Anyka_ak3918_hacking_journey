use super::*;
use crate::osd::OsdChannel;

const FONT_SIZE: u16 = 16;
/// 128 ASCII glyphs of 16 bytes each (size 16 -> size*size/16 bytes).
const ASCII_LEN: usize = 128 * 16;

fn synthetic_font() -> Vec<u8> {
    let mut bytes = vec![0u8; ASCII_LEN];
    // 'A': single front pixel at glyph (0, 0) — MSB-first row 0.
    bytes[0x41 * 16] = 0x80;
    // 'B': two front pixels at glyph (0, 0) and (1, 0).
    bytes[0x42 * 16] = 0xc0;
    bytes
}

#[test]
fn test_font_from_ascii_bytes_returns_glyphs() {
    let font =
        Font::from_ascii_bytes(FONT_SIZE, &synthetic_font()).expect("synthetic font is valid");
    assert_eq!(font.size(), FONT_SIZE);
    assert_eq!(
        font.glyph(0x41),
        Some(&[0x80u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0][..])
    );
    assert_eq!(font.glyph(0x42).map(|glyph| glyph[0]), Some(0xc0));
    assert_eq!(font.glyph(0x80), None);
    assert_eq!(font.glyph(0xffff), None);
}

#[test]
fn test_font_load_rejects_short_file() {
    assert!(matches!(
        Font::from_ascii_bytes(FONT_SIZE, &[0; 16]),
        Err(OsdError::InvalidFont)
    ));
    assert!(matches!(
        Font::from_ascii_bytes(FONT_SIZE, &vec![0; ASCII_LEN - 1]),
        Err(OsdError::InvalidFont)
    ));
}

#[test]
fn test_font_rejects_bad_size() {
    let bytes = synthetic_font();
    for size in [0u16, 12, 100, 20] {
        assert!(
            matches!(
                Font::from_ascii_bytes(size, &bytes),
                Err(OsdError::InvalidFont)
            ),
            "size {size} must be rejected"
        );
    }
    assert!(Font::from_ascii_bytes(FONT_SIZE, &bytes).is_ok());
}

#[test]
fn test_font_glyph_height_and_advance() {
    let font =
        Font::from_ascii_bytes(FONT_SIZE, &synthetic_font()).expect("synthetic font is valid");
    assert_eq!(font.glyph_height(OsdChannel::Main), 32);
    assert_eq!(font.glyph_height(OsdChannel::Sub), 16);
    assert_eq!(font.advance(OsdChannel::Main), 16);
    assert_eq!(font.advance(OsdChannel::Sub), 8);
}

#[test]
fn test_font_load_reads_ascii_table_from_file() {
    let path = std::env::temp_dir().join(format!(
        "anyka-sdk-osd-font-test-{}.bin",
        std::process::id()
    ));
    std::fs::write(&path, synthetic_font()).expect("write temp font");
    let font = Font::load(&path, FONT_SIZE);
    let _ = std::fs::remove_file(&path);
    let font = font.expect("temp font loads");
    assert_eq!(font.glyph(0x41).map(|glyph| glyph[0]), Some(0x80));

    // A truncated file fails loudly.
    std::fs::write(&path, [0u8; 64]).expect("write truncated temp font");
    assert!(matches!(
        Font::load(&path, FONT_SIZE),
        Err(OsdError::InvalidFont)
    ));
    let _ = std::fs::remove_file(&path);
}
