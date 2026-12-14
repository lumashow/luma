use super::*;

#[test]
fn hex_parses_and_prints() {
    let parse = |s| Hex::parse(s, Hex([0; 3]), Hex([255; 3]));
    assert_eq!(parse("#FF8000"), Some(Hex([255, 128, 0])));
    assert_eq!(parse("ff8000"), Some(Hex([255, 128, 0])));
    assert_eq!(parse("#f80"), Some(Hex([255, 136, 0])));
    assert_eq!(parse("#ff80"), None);
    assert_eq!(parse("zzzzzz"), None);
    assert_eq!(Hex([255, 128, 0]).to_string(), "#FF8000");
}

#[test]
fn alpha_decodes_by_regime() {
    let rgb = [0.2, 0.4, 0.6];
    assert_eq!(ColorArg::decode(rgb, 0.).mode, ColorMode::Inherit);
    assert_eq!(ColorArg::decode(rgb, -0.5).mode, ColorMode::Inherit);
    assert_eq!(ColorArg::decode(rgb, 1.).mode, ColorMode::Override);
    assert_eq!(ColorArg::decode(rgb, 1.5).mode, ColorMode::Override);
    assert_eq!(ColorArg::decode(rgb, 0.35).mode, ColorMode::Mix(0.35));
}

#[test]
fn the_wire_round_trips() {
    let rgb = [0.9, 0.1, 0.5];
    for arg in [
        ColorArg {
            rgb,
            mode: ColorMode::Inherit,
        },
        ColorArg {
            rgb,
            mode: ColorMode::Override,
        },
        ColorArg {
            rgb,
            mode: ColorMode::Mix(0.5),
        },
        ColorArg {
            rgb,
            mode: ColorMode::Mix(0.996),
        },
    ] {
        let (stored_rgb, alpha) = arg.encode();
        assert_eq!(ColorArg::decode(stored_rgb, alpha), arg);
    }
}

#[test]
fn a_degenerate_mix_stays_a_mix() {
    let rgb = [0., 0., 0.];
    for amount in [0., -1., 1., 2.] {
        let (_, alpha) = ColorArg {
            rgb,
            mode: ColorMode::Mix(amount),
        }
        .encode();
        assert!(
            matches!(ColorArg::decode(rgb, alpha).mode, ColorMode::Mix(_)),
            "mix({amount}) came back as {:?}",
            ColorArg::decode(rgb, alpha).mode
        );
    }
}

#[test]
fn with_mode_keeps_the_color_and_the_mix_memory() {
    let rgb = [0.3, 0.6, 0.9];
    let mixed = ColorArg {
        rgb,
        mode: ColorMode::Mix(0.25),
    };
    let inherited = mixed.with_mode(0);
    assert_eq!(inherited.rgb, rgb);
    assert_eq!(inherited.mode, ColorMode::Inherit);
    // Coming back to mix from inherit forgets the amount — the wire
    // dropped it — and lands on the default.
    assert_eq!(inherited.with_mode(2).mode, ColorMode::Mix(MIX_DEFAULT));
    assert_eq!(mixed.with_mode(2).mode, ColorMode::Mix(0.25));
    assert_eq!(mixed.with_mode(1).mode, ColorMode::Override);
}

#[test]
fn the_picker_reaches_rec2020() {
    let green = Chroma {
        xy: color_space::REC2020_PRIMARIES[1],
        level: 1.,
    }
    .light();
    for (a, b) in green.iter().zip([0., 1., 0.]) {
        assert!(
            (a - b).abs() < 1e-5,
            "Rec. 2020 green came back as {green:?}"
        );
    }
    assert!(!in_srgb(green));
    for light in [[0.2, 0.4, 0.6], [0.9, 0.01, 0.5], [0.05, 0.05, 0.05]] {
        let back = Chroma::of_light(light).light();
        for (a, b) in light.iter().zip(back.iter()) {
            assert!((a - b).abs() < 1e-5, "{light:?} came back as {back:?}");
        }
    }
}

#[test]
fn black_takes_whites_chromaticity() {
    let black = Chroma::of_light([0.; 3]);
    assert_eq!(black.xy, color_space::D65);
    assert_eq!(black.light(), [0.; 3]);
}

#[test]
fn hex_is_srgb() {
    let orange = Hex([255, 128, 0]);
    let light = orange.light();
    assert!(in_srgb(light));
    assert!(light[1] < 0.3, "green is linear: {light:?}");
    assert_eq!(Hex::of_light(light), orange);
    let [r, g, b] = Hex::of_light([0., 1., 0.]).0;
    assert!(g > 200 && g > r.max(b) + 64, "{r} {g} {b}");
}
