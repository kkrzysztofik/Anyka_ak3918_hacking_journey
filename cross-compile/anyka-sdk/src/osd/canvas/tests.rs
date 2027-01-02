use super::*;

const FONT_SIZE: u16 = 16;

fn synthetic_font() -> Font {
    let mut bytes = vec![0u8; 128 * 16];
    // 'A': single front pixel at glyph (0, 0).
    bytes[0x41 * 16] = 0x80;
    // 'B': front pixels at glyph (0, 0) and (1, 0).
    bytes[0x42 * 16] = 0xc0;
    Font::from_ascii_bytes(FONT_SIZE, &bytes).expect("synthetic font is valid")
}

fn pixel_at(bytes: &[u8], width: u32, x: u32, y: u32) -> u8 {
    let byte = bytes[y as usize * (width as usize / 2) + x as usize / 2];
    if x.is_multiple_of(2) {
        byte & 0x0f
    } else {
        (byte & 0xf0) >> 4
    }
}

fn count_pixels(bytes: &[u8], value: u8) -> usize {
    bytes
        .iter()
        .flat_map(|byte| [byte & 0x0f, (byte & 0xf0) >> 4])
        .filter(|nibble| *nibble == value)
        .count()
}

fn test_style() -> OsdStyle {
    OsdStyle {
        foreground: 1,
        background: 2,
        edge: 3,
        alpha: 80,
    }
}

#[test]
fn test_canvas_draw_str_writes_front_background_and_edge() {
    let font = synthetic_font();
    let mut bytes = [0u8; 16 * 16 / 2];
    {
        let mut canvas = Canvas::new(&mut bytes, 16, 16).expect("canvas is valid");
        canvas
            .draw_str(&font, 16, &test_style(), 0, 0, &[0x41])
            .expect("draw succeeds");
    }
    // Glyph cell is 8x16: front pixel, background fill, and a one-pixel edge.
    // The vendor draw_edge paints the edge on every non-front pixel with a
    // front neighbour, including background pixels inside the glyph cell.
    assert_eq!(pixel_at(&bytes, 16, 0, 0), 1);
    assert_eq!(pixel_at(&bytes, 16, 1, 0), 3);
    // (0, 1) sits under the front pixel: edge colour.
    assert_eq!(pixel_at(&bytes, 16, 0, 1), 3);
    // (1, 1) has no front neighbour: background stays.
    assert_eq!(pixel_at(&bytes, 16, 1, 1), 2);
    // (2, 0) is two pixels from the front pixel: background stays.
    assert_eq!(pixel_at(&bytes, 16, 2, 0), 2);
    // Outside the expanded draw box the canvas is untouched.
    assert_eq!(pixel_at(&bytes, 16, 12, 12), 0);
}

#[test]
fn test_canvas_draw_str_handles_odd_origin_nibbles() {
    let font = synthetic_font();
    let mut bytes = [0u8; 16 * 32 / 2];
    {
        let mut canvas = Canvas::new(&mut bytes, 16, 32).expect("canvas is valid");
        canvas
            .draw_str(&font, 16, &test_style(), 1, 1, &[0x42])
            .expect("draw succeeds");
    }
    // Glyph pixel (0, 0) lands at canvas (1, 1): high nibble of the first byte
    // of row 1; glyph pixel (1, 0) lands at canvas (2, 1): low nibble of the
    // next byte. An odd origin must not shift the byte or the parity.
    assert_eq!(bytes[8] & 0xf0, 1 << 4);
    assert_eq!(bytes[9] & 0x0f, 1);
    // No wrap: the previous row and the rest of the canvas hold no front pixel.
    assert_eq!(bytes[7], 0);
    assert_eq!(count_pixels(&bytes, 1), 2);
}

#[test]
fn test_canvas_draw_str_clips_right_edge_without_wrap() {
    let font = synthetic_font();

    // Glyphs that do not fit before the right edge are not drawn at all.
    let mut blocked = [0u8; 16 * 16 / 2];
    {
        let mut canvas = Canvas::new(&mut blocked, 16, 16).expect("canvas is valid");
        assert!(matches!(
            canvas.draw_str(&font, 16, &test_style(), 12, 0, &[0x41, 0x41, 0x41]),
            Err(OsdError::OutOfBounds)
        ));
    }
    assert!(blocked.iter().all(|byte| *byte == 0));

    // The first glyph fits (8 + 8 <= 16); the rest stop before the edge.
    let mut fits = [0u8; 16 * 16 / 2];
    {
        let mut canvas = Canvas::new(&mut fits, 16, 16).expect("canvas is valid");
        canvas
            .draw_str(&font, 16, &test_style(), 8, 0, &[0x41, 0x41, 0x41, 0x41])
            .expect("draw succeeds");
    }
    assert_eq!(pixel_at(&fits, 16, 8, 0), 1);
    // Pixels well before the draw origin stay zero: no wrap into earlier bytes.
    assert!(fits[..3].iter().all(|byte| *byte == 0));
    // Only the single glyph was drawn: exactly one front pixel.
    assert_eq!(count_pixels(&fits, 1), 1);
}

#[test]
fn test_canvas_draw_str_rejects_bad_y_and_non_ascii() {
    let font = synthetic_font();
    let mut bytes = [0u8; 16 * 16 / 2];
    let mut canvas = Canvas::new(&mut bytes, 16, 16).expect("canvas is valid");

    assert!(matches!(
        canvas.draw_str(&font, 16, &test_style(), 0, -1, &[0x41]),
        Err(OsdError::OutOfBounds)
    ));
    assert!(matches!(
        canvas.draw_str(&font, 16, &test_style(), 0, 16, &[0x41]),
        Err(OsdError::OutOfBounds)
    ));
    assert!(matches!(
        canvas.draw_str(&font, 16, &test_style(), 16, 0, &[0x41]),
        Err(OsdError::OutOfBounds)
    ));
    assert!(matches!(
        canvas.draw_str(&font, 16, &test_style(), 0, 0, &[]),
        Err(OsdError::GlyphCount)
    ));
    assert!(matches!(
        canvas.draw_str(&font, 16, &test_style(), 0, 0, &[0x41; 129]),
        Err(OsdError::GlyphCount)
    ));
    // Non-ASCII codes are rejected before the canvas is touched.
    assert!(matches!(
        canvas.draw_str(&font, 16, &test_style(), 0, 0, &[0x41, 0x380]),
        Err(OsdError::UnsupportedGlyph(0x380))
    ));
    assert!(bytes.iter().all(|byte| *byte == 0));
}

#[test]
fn test_canvas_clear_clamps_and_handles_odd_rectangles() {
    let mut bytes = [0x11u8; 8 * 8 / 2];
    {
        let mut canvas = Canvas::new(&mut bytes, 8, 8).expect("canvas is valid");
        // Odd origin and odd size: only pixels (1, 1)..=(3, 3) are zeroed.
        canvas.clear(1, 1, 3, 3).expect("clear succeeds");
    }
    for y in 0..8 {
        for x in 0..8 {
            let cleared = (1..=3).contains(&x) && (1..=3).contains(&y);
            let expected = if cleared { 0 } else { 1 };
            assert_eq!(pixel_at(&bytes, 8, x, y), expected);
        }
    }

    // Rectangles past the canvas are clamped, not rejected.
    let mut bytes = [0x11u8; 8 * 8 / 2];
    {
        let mut canvas = Canvas::new(&mut bytes, 8, 8).expect("canvas is valid");
        canvas.clear(6, 6, 8, 8).expect("clear succeeds");
    }
    assert_eq!(pixel_at(&bytes, 8, 6, 6), 0);
    assert_eq!(pixel_at(&bytes, 8, 7, 7), 0);
    assert_eq!(pixel_at(&bytes, 8, 5, 6), 1);
}

#[test]
fn test_canvas_clear_rejects_origin_outside() {
    let mut bytes = [0u8; 8 * 8 / 2];
    let mut canvas = Canvas::new(&mut bytes, 8, 8).expect("canvas is valid");
    assert!(matches!(
        canvas.clear(-1, 0, 2, 2),
        Err(OsdError::OutOfBounds)
    ));
    assert!(matches!(
        canvas.clear(0, -1, 2, 2),
        Err(OsdError::OutOfBounds)
    ));
    assert!(matches!(
        canvas.clear(8, 0, 2, 2),
        Err(OsdError::OutOfBounds)
    ));
    assert!(matches!(
        canvas.clear(0, 8, 2, 2),
        Err(OsdError::OutOfBounds)
    ));
}

#[test]
fn test_canvas_new_rejects_bad_geometry() {
    let mut bytes = [0u8; 8];
    assert!(matches!(
        Canvas::new(&mut bytes, 0, 8),
        Err(OsdError::InvalidRect)
    ));
    assert!(matches!(
        Canvas::new(&mut bytes, 8, 0),
        Err(OsdError::InvalidRect)
    ));
    assert!(matches!(
        Canvas::new(&mut bytes, 3, 8),
        Err(OsdError::InvalidRect)
    ));
    assert!(matches!(
        Canvas::new(&mut bytes, 8, 8),
        Err(OsdError::InvalidRect)
    ));
    assert!(Canvas::new(&mut bytes, 4, 4).is_ok());
}

#[test]
fn test_canvas_draw_str_reads_packed_font_rows_at_size_24() {
    let glyph_bytes = 24 * 24 / 16;
    let mut font_bytes = vec![0u8; 128 * glyph_bytes];
    // 'A': one front pixel at source (0, 1). A 24px row is 12 bits wide, so
    // source row 1 starts at bit 12: byte 1, bit 3 (MSB-first 0x08).
    font_bytes[0x41 * glyph_bytes + 1] = 0x08;
    let font = Font::from_ascii_bytes(24, &font_bytes).expect("size 24 font is valid");
    let mut bytes = [0u8; 24 * 24 / 2];
    {
        let mut canvas = Canvas::new(&mut bytes, 24, 24).expect("canvas is valid");
        canvas
            .draw_str(&font, 24, &test_style(), 0, 0, &[0x41])
            .expect("draw succeeds");
    }
    assert_eq!(pixel_at(&bytes, 24, 0, 1), 1);
    assert_eq!(count_pixels(&bytes, 1), 1);
}

#[test]
fn test_canvas_draw_str_scales_glyph_two_times_for_main() {
    let font = synthetic_font();
    let mut bytes = [0u8; 16 * 32 / 2];
    {
        let mut canvas = Canvas::new(&mut bytes, 16, 32).expect("canvas is valid");
        canvas
            .draw_str(&font, 32, &test_style(), 0, 0, &[0x41])
            .expect("draw succeeds");
    }
    for y in 0..2 {
        for x in 0..2 {
            assert_eq!(pixel_at(&bytes, 16, x, y), 1);
        }
    }
    assert_ne!(pixel_at(&bytes, 16, 2, 0), 1);
    assert_eq!(count_pixels(&bytes, 1), 4);
}

#[test]
fn test_canvas_draw_str_edge_equal_foreground_does_not_cascade() {
    let font = synthetic_font();
    let mut bytes = [0u8; 16 * 16 / 2];
    let style = OsdStyle {
        foreground: 1,
        background: 2,
        edge: 1,
        alpha: 80,
    };
    {
        let mut canvas = Canvas::new(&mut bytes, 16, 16).expect("canvas is valid");
        canvas
            .draw_str(&font, 16, &style, 0, 0, &[0x41])
            .expect("draw succeeds");
    }
    // One glyph pixel plus its two edge pixels, but no propagation beyond.
    assert_eq!(count_pixels(&bytes, 1), 3);
    assert_eq!(pixel_at(&bytes, 16, 1, 1), 2);
    assert_eq!(pixel_at(&bytes, 16, 2, 0), 2);
}

#[test]
fn test_canvas_draw_str_clears_stale_outline_on_redraw() {
    let font = synthetic_font();
    let mut bytes = [0u8; 16 * 32 / 2];
    // Adjacent canvas content outside the halo must survive the redraw.
    bytes[20 * 8 + 5] = 0x05;
    {
        let mut canvas = Canvas::new(&mut bytes, 16, 32).expect("canvas is valid");
        canvas
            .draw_str(&font, 16, &test_style(), 1, 1, &[0x41])
            .expect("draw succeeds");
    }
    assert_eq!(pixel_at(&bytes, 16, 1, 0), 3);
    assert_eq!(pixel_at(&bytes, 16, 0, 1), 3);
    {
        let mut canvas = Canvas::new(&mut bytes, 16, 32).expect("canvas is valid");
        canvas
            .draw_str(&font, 16, &test_style(), 1, 1, &[0x20])
            .expect("redraw succeeds");
    }
    assert_eq!(pixel_at(&bytes, 16, 1, 0), 2);
    assert_eq!(pixel_at(&bytes, 16, 0, 1), 2);
    assert_eq!(pixel_at(&bytes, 16, 10, 20), 5);
}

#[test]
fn test_canvas_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<Canvas<'_>>();
    assert_send::<Font>();
}
