//! The specification's XML attribute value types (Table 1).

use glam::{DMat3, DMat4, DQuat, DVec3, DVec4};
use roxmltree::Node;

use crate::{refuse, Refused, MAX_NAME};

/// How far a printed rotation may be from a true one. Files carry six decimals.
const RIGID: f64 = 1e-4;
/// Metres: past this a position is not a part of a fixture.
const REACH: f64 = 100.0;
/// Bytes of a `Position`, which a reference reads again. Published ones are
/// under three hundred.
const MAX_POSITION: usize = 1024;

pub fn float(node: Node, attribute: &str, default: f64) -> Result<f64, Refused> {
    let Some(text) = node.attribute(attribute) else {
        return Ok(default);
    };
    if text.len() > MAX_NAME {
        return refuse(format!("{attribute} is too long"));
    }
    match text.trim().parse::<f64>() {
        Ok(v) if v.is_finite() => Ok(v),
        _ => refuse(format!("{attribute}={text:?} is not a number")),
    }
}

/// `{a,b,c,x}{d,e,f,y}{g,h,i,z}{0,0,0,1}`: row by row, the translation in the
/// fourth column, metres. A part is only ever turned and moved, so a matrix
/// that scales, shears or mirrors is refused.
pub fn position(node: Node) -> Result<DMat4, Refused> {
    let Some(text) = node.attribute("Position") else {
        return Ok(DMat4::IDENTITY);
    };
    if text.len() > MAX_POSITION {
        return refuse("a Position is too long");
    }
    let bad = || Refused(format!("Position {text:?} is not a rigid transform"));
    let rows = rows(text).ok_or_else(bad)?;
    let matrix = DMat4::from_cols(rows[0], rows[1], rows[2], rows[3]).transpose();
    let turn = DMat3::from_mat4(matrix);
    let at = matrix.w_axis.truncate();
    if !(turn * turn.transpose()).abs_diff_eq(DMat3::IDENTITY, RIGID)
        || turn.determinant() < 0.0
        || !rows[3].abs_diff_eq(DVec4::W, RIGID)
        || at.abs().max_element() > REACH
    {
        return Err(bad());
    }
    Ok(DMat4::from_rotation_translation(
        DQuat::from_mat3(&turn).normalize(),
        DVec3::new(at.x, at.y, at.z),
    ))
}

fn rows(text: &str) -> Option<[DVec4; 4]> {
    let mut rows = [DVec4::ZERO; 4];
    let mut given = text.trim().strip_suffix('}')?.split('}');
    for row in &mut rows {
        let mut cells = given.next()?.trim_start().strip_prefix('{')?.split(',');
        for i in 0..4 {
            row[i] = cells.next()?.trim().parse().ok()?;
        }
        if cells.next().is_some() || !row.is_finite() {
            return None;
        }
    }
    given.next().is_none().then_some(rows)
}

/// A `DMXValue` at a channel's resolution of `width` bytes (1 to 4).
///
/// `value/n` is an `n`-byte value. A wider channel repeats its bytes, so
/// `255/1` is full at any width; `value/ns` appends zero bytes instead.
pub fn dmx(text: &str, width: usize) -> Result<u32, Refused> {
    dmx_bytes(text.trim(), width)
        .ok_or_else(|| Refused(format!("{text:?} is not a DMX value with its byte count")))
}

fn dmx_bytes(text: &str, width: usize) -> Option<u32> {
    let (value, bytes) = text.split_once('/')?;
    let (bytes, shift) = match bytes.strip_suffix('s') {
        Some(bytes) => (bytes, true),
        None => (bytes, false),
    };
    let bytes: usize = bytes.parse().ok().filter(|n| (1..=4).contains(n))?;
    let value: u32 = value.parse().ok()?;
    let all = value.to_be_bytes();
    let (over, given) = all.split_at(4 - bytes);
    if over.iter().any(|&b| b != 0) {
        return None;
    }
    Some((0..width).fold(0, |out, i| {
        let byte = match given.get(i) {
            Some(&b) => b,
            None if shift => 0,
            None => given[i % bytes],
        };
        out << 8 | u32::from(byte)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dmx_value_takes_the_channels_width() {
        for (text, width, want) in [
            ("255/1", 1, 255),
            ("255/1", 2, 65535),
            ("255/1s", 2, 65280),
            ("32768/2", 2, 32768),
            ("32768/2", 1, 128),
            ("18/1", 3, 0x12_12_12),
            ("4660/2", 3, 0x12_34_12),
            ("4660/2s", 3, 0x12_34_00),
            ("4294967295/4", 4, u32::MAX),
        ] {
            assert_eq!(dmx(text, width), Ok(want), "{text} at {width}");
        }
    }

    #[test]
    fn a_dmx_value_that_does_not_say_its_width_or_outgrows_it_is_refused() {
        for text in ["", "255", "256/1", "1/0", "1/5", "-1/1", "1/1x", "None"] {
            assert!(dmx(text, 2).is_err(), "{text:?}");
        }
    }

    #[test]
    fn a_position_is_rows_with_the_translation_last() {
        let rows = rows("{1,0,0,0.5} {0,1,0,-2}{0,0,1,3}{0,0,0,1}").unwrap();
        assert_eq!(rows[1], DVec4::new(0.0, 1.0, 0.0, -2.0));
        for bad in [
            "",
            "{1,0,0}{0,1,0}{0,0,1}{0,0,0}",
            "{1,0,0,0}{0,1,0,0}{0,0,1,0}",
            "{1,0,0,0}{0,1,0,0}{0,0,1,0}{0,0,0,1}{0,0,0,1}",
            "{1,0,0,nan}{0,1,0,0}{0,0,1,0}{0,0,0,1}",
            "{1,0,0,0,0}{0,1,0,0}{0,0,1,0}{0,0,0,1}",
        ] {
            assert_eq!(super::rows(bad), None, "{bad:?}");
        }
    }
}
