use super::*;

#[test]
fn test_style_validation_rejects_bad_palette_and_alpha() {
    let style = OsdStyle {
        foreground: 1,
        background: 2,
        edge: 2,
        alpha: 80,
    };
    assert!(style.validate().is_ok());
    let boundary = OsdStyle {
        foreground: 0,
        background: 15,
        edge: 0,
        alpha: 100,
    };
    assert!(boundary.validate().is_ok());
    let bad_foreground = OsdStyle {
        foreground: 16,
        ..OsdStyle::default()
    };
    assert!(matches!(
        bad_foreground.validate(),
        Err(OsdError::InvalidStyle)
    ));
    let bad_background = OsdStyle {
        background: 16,
        ..OsdStyle::default()
    };
    assert!(matches!(
        bad_background.validate(),
        Err(OsdError::InvalidStyle)
    ));
    let bad_edge = OsdStyle {
        edge: 16,
        ..OsdStyle::default()
    };
    assert!(matches!(bad_edge.validate(), Err(OsdError::InvalidStyle)));
    let alpha_zero = OsdStyle {
        alpha: 0,
        ..OsdStyle::default()
    };
    assert!(matches!(alpha_zero.validate(), Err(OsdError::InvalidStyle)));
    let alpha_hundred_one = OsdStyle {
        alpha: 101,
        ..OsdStyle::default()
    };
    assert!(matches!(
        alpha_hundred_one.validate(),
        Err(OsdError::InvalidStyle)
    ));
    let default = OsdStyle::default();
    assert_eq!(
        (
            default.foreground,
            default.background,
            default.edge,
            default.alpha,
        ),
        (1, 2, 2, 80)
    );
    assert!(default.validate().is_ok());
}

#[test]
fn test_internal_alpha_matches_vendor_formula() {
    // The vendor ak_osd_set_alpha transform is (15 * alpha) / 100.
    assert_eq!(
        OsdStyle {
            alpha: 100,
            ..OsdStyle::default()
        }
        .internal_alpha(),
        15
    );
    assert_eq!(
        OsdStyle {
            alpha: 80,
            ..OsdStyle::default()
        }
        .internal_alpha(),
        12
    );
    assert_eq!(
        OsdStyle {
            alpha: 1,
            ..OsdStyle::default()
        }
        .internal_alpha(),
        0
    );
}
