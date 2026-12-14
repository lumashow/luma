use super::*;

#[test]
fn a_preset_is_found_again() {
    let presets = gradient_presets();
    assert!(!presets.is_empty());
    for (at, (_, value)) in presets.iter().enumerate() {
        assert_eq!(presets.iter().position(|(_, p)| p.close(value)), Some(at));
    }
    let StripValue::Gradient(mut edited) = gradient_presets()[0].1.clone() else {
        unreachable!()
    };
    edited.move_stop(1, 0.3);
    let edited = StripValue::Gradient(edited);
    assert!(!gradient_presets().iter().any(|(_, p)| p.close(&edited)));
}

#[test]
fn curve_points_move_between_their_neighbours() {
    let mut value = StripValue::Number(Envelope::linear(vec![[0., 0.], [1., 1.]]));
    let i = value.insert(0.5).unwrap();
    assert_eq!(i, 1);
    value.move_x(1, 2.);
    let x = value.point(1)[0];
    assert!(x > 0.99 && x < 1., "{x}");
    value.move_x(0, 0.5);
    assert_eq!(value.point(0)[0], 0.);
    let StripValue::Number(curve) = &value else {
        unreachable!()
    };
    assert!(curve.validate().is_ok());
}

#[test]
fn dragged_points_keep_x_strictly_increasing() {
    let mut value = StripValue::Number(Envelope::linear(vec![[0., 0.], [1., 1.]]));
    value.insert(0.25).unwrap();
    value.insert(0.5).unwrap();
    value.move_x(1, 0.);
    let x1 = value.point(1)[0];
    assert!(x1 > 0. && x1 < 0.01, "{x1}");
    value.move_x(2, 0.);
    let x2 = value.point(2)[0];
    assert!(x2 > x1, "{x2} vs {x1}");
    let StripValue::Number(curve) = &value else {
        unreachable!()
    };
    assert!(curve.validate().is_ok());
}
