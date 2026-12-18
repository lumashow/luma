//! The network behind [`super::score`]: a stem convolution, four dilated
//! depthwise-separable blocks over the track's 64 bins, three poolings of what
//! they find, and a small head that reads those beside the whole-track
//! figures. 13,041 weights, stored as half floats in the order they are read
//! here.

use std::sync::LazyLock;

use super::features::{Features, BINS, CHANNELS, GLOBALS};

const WEIGHTS: &[u8] = include_bytes!("completeness_v1.bin");

/// One channel's value in every bin of the track.
type Lane = [f32; BINS];

const STEM: usize = 24;
const WIDE: usize = 32;
const QUARTERS: usize = 4;
const QUARTER_FEATURES: usize = 8;
const POOLED: usize = 2 * WIDE + QUARTER_FEATURES * QUARTERS;

pub(super) static MODEL: LazyLock<Model> = LazyLock::new(|| Model::read(&decode(WEIGHTS)));

pub(super) struct Model {
    stem: Dense,
    blocks: [Block; 4],
    quarters: Dense,
    hidden: [Dense; 2],
    head: Dense,
}

/// `bias[o] + Σ weight[o][i] · input[i]`, the one sum every layer here is.
struct Dense {
    weight: Box<[f32]>,
    bias: Box<[f32]>,
    inputs: usize,
}

impl Dense {
    fn read(weights: &mut &[f32], outputs: usize, inputs: usize) -> Self {
        let mut take = |count: usize| {
            let (head, rest) = weights.split_at(count);
            *weights = rest;
            head.into()
        };
        Self {
            weight: take(outputs * inputs),
            bias: take(outputs),
            inputs,
        }
    }

    fn at(&self, output: usize, input: impl Fn(usize) -> f32) -> f32 {
        self.weight[output * self.inputs..][..self.inputs]
            .iter()
            .enumerate()
            .fold(self.bias[output], |sum, (index, weight)| {
                sum + input(index) * weight
            })
    }
}

/// A five-tap convolution within each channel, its taps `dilation` bins
/// apart, then a mix across channels. A block that keeps its width adds its
/// input back.
struct Block {
    within: Dense,
    across: Dense,
    dilation: usize,
}

const TAPS: usize = 5;

impl Block {
    fn read(weights: &mut &[f32], inputs: usize, outputs: usize, dilation: usize) -> Self {
        Self {
            within: Dense::read(weights, inputs, TAPS),
            across: Dense::read(weights, outputs, inputs),
            dilation,
        }
    }

    fn run(&self, input: &[Lane]) -> Vec<Lane> {
        let spread: Vec<Lane> = (0..input.len())
            .map(|channel| {
                std::array::from_fn(|bin| {
                    self.within.at(channel, |tap| {
                        tapped(&input[channel], bin, tap * self.dilation, 2 * self.dilation)
                    })
                })
            })
            .collect();
        let outputs = self.across.bias.len();
        (0..outputs)
            .map(|output| {
                std::array::from_fn(|bin| {
                    let mixed = silu(self.across.at(output, |channel| spread[channel][bin]));
                    if outputs == input.len() {
                        input[output][bin] + mixed
                    } else {
                        mixed
                    }
                })
            })
            .collect()
    }
}

/// The bin `forward - back` away from `bin`, zero past either end of the
/// track.
fn tapped(lane: &Lane, bin: usize, forward: usize, back: usize) -> f32 {
    (bin + forward)
        .checked_sub(back)
        .and_then(|at| lane.get(at))
        .copied()
        .unwrap_or(0.0)
}

fn silu(x: f32) -> f32 {
    x / (1.0 + (-x).exp())
}

impl Model {
    fn read(mut weights: &[f32]) -> Self {
        let weights = &mut weights;
        let model = Self {
            stem: Dense::read(weights, STEM, CHANNELS * 3),
            blocks: [
                Block::read(weights, STEM, STEM, 1),
                Block::read(weights, STEM, WIDE, 2),
                Block::read(weights, WIDE, WIDE, 4),
                Block::read(weights, WIDE, WIDE, 8),
            ],
            quarters: Dense::read(weights, QUARTER_FEATURES, WIDE),
            hidden: [
                Dense::read(weights, 48, POOLED + GLOBALS),
                Dense::read(weights, 24, 48),
            ],
            head: Dense::read(weights, 1, 24),
        };
        assert!(
            weights.is_empty(),
            "the weight file is longer than the model"
        );
        model
    }

    pub(super) fn run(&self, features: &Features) -> f32 {
        let mut lanes: Vec<Lane> = (0..STEM)
            .map(|output| {
                std::array::from_fn(|bin| {
                    silu(self.stem.at(output, |index| {
                        tapped(&features.lanes[index / 3], bin, index % 3, 1)
                    }))
                })
            })
            .collect();
        for block in &self.blocks {
            lanes = block.run(&lanes);
        }

        // What the lanes hold on average, at their strongest, and quarter by
        // quarter of the track; then the figures that describe it whole.
        let mut pooled = Vec::with_capacity(POOLED + GLOBALS);
        pooled.extend(lanes.iter().map(|lane| mean(lane.iter().copied())));
        pooled.extend(
            lanes
                .iter()
                .map(|lane| lane.iter().copied().fold(f32::NEG_INFINITY, f32::max)),
        );
        let quarter = BINS / QUARTERS;
        for feature in 0..QUARTER_FEATURES {
            for start in (0..BINS).step_by(quarter) {
                let bins = start..start + quarter;
                pooled.push(mean(bins.map(|bin| {
                    self.quarters.at(feature, |channel| lanes[channel][bin])
                })));
            }
        }
        pooled.extend_from_slice(&features.globals);

        let mut hidden = pooled;
        for layer in &self.hidden {
            hidden = (0..layer.bias.len())
                .map(|output| silu(layer.at(output, |index| hidden[index])))
                .collect();
        }
        let logit = self.head.at(0, |index| hidden[index]);
        1.0 / (1.0 + (-logit).exp())
    }
}

fn mean(values: impl ExactSizeIterator<Item = f32>) -> f32 {
    let count = values.len() as f32;
    values.sum::<f32>() / count
}

fn decode(halves: &[u8]) -> Vec<f32> {
    let (halves, _) = halves.as_chunks::<2>();
    halves
        .iter()
        .map(|half| half_to_f32(u16::from_le_bytes(*half)))
        .collect()
}

/// An IEEE 754 half float widened to single precision, exactly.
fn half_to_f32(half: u16) -> f32 {
    let sign = u32::from(half & 0x8000) << 16;
    let exponent = u32::from(half >> 10) & 0x1f;
    let fraction = u32::from(half & 0x03ff);
    let bits = match exponent {
        // Zero, or a subnormal half: `fraction · 2⁻²⁴`, which single
        // precision holds as a normal number.
        0 => return f32::from_bits(sign | 1f32.to_bits()) * fraction as f32 * 2f32.powi(-24),
        0x1f => sign | 0x7f80_0000 | (fraction << 13),
        _ => sign | ((exponent + 127 - 15) << 23) | (fraction << 13),
    };
    f32::from_bits(bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Single precision narrowed back to a half, for values a half holds
    /// exactly: the inverse `half_to_f32` is checked against.
    fn f32_to_half(value: f32) -> u16 {
        let bits = value.to_bits();
        let sign = ((bits >> 16) & 0x8000) as u16;
        let exponent = ((bits >> 23) & 0xff) as i32;
        let fraction = bits & 0x007f_ffff;
        if exponent == 0xff {
            return sign | 0x7c00 | (fraction >> 13) as u16;
        }
        if value == 0.0 {
            return sign;
        }
        let half_exponent = exponent - 127 + 15;
        if half_exponent <= 0 {
            let shifted = (fraction | 0x0080_0000) >> (14 - half_exponent);
            return sign | shifted as u16;
        }
        sign | ((half_exponent as u16) << 10) | (fraction >> 13) as u16
    }

    #[test]
    fn every_half_float_widens_and_narrows_back_to_itself() {
        for half in 0..=u16::MAX {
            let wide = half_to_f32(half);
            assert_eq!(f32_to_half(wide), half, "{half:#06x} widened to {wide}");
        }
    }

    #[test]
    fn the_embedded_weights_load_bit_for_bit() {
        let weights = decode(WEIGHTS);
        assert!(weights.iter().all(|weight| weight.is_finite()));
        let narrowed: Vec<u8> = weights
            .iter()
            .flat_map(|weight| f32_to_half(*weight).to_le_bytes())
            .collect();
        assert_eq!(narrowed, WEIGHTS);
        // Reading consumes exactly the file: a model of another shape would
        // leave weights over or run out of them.
        Model::read(&weights);
    }
}
