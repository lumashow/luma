//! A frame stays a pure function of its inputs, the current live values
//! among them. A graph reads them through a [`ControlSource`] bound with
//! [`crate::PreparedGraph::with_controls`]; with none bound, every one reads
//! 0, a color black. The graph names each input by its node; the host
//! decides what that node reads: a venue's control by the node's name, or a
//! value of the pattern the graph belongs to.
use crate::*;
use std::collections::BTreeMap;

pub trait ControlSource: std::fmt::Debug + Send + Sync {
    /// A fader's or a button's value now, 0–1. A value the source does not
    /// know reads its own default, which the source chooses.
    fn value(&self, input: &crate::clip_graph::LiveInput) -> f64;
    /// A live color now: linear Rec. 2020 rgb, each channel 0–1. A color
    /// the source does not know reads its own default.
    fn color(&self, input: &crate::clip_graph::LiveInput) -> [f64; 3];
    /// A button's turns on so far, on the beats the graph is evaluated at,
    /// for the press clocks that count them (`time(on=button)`). A source
    /// where nobody presses answers none.
    fn presses(&self, input: &crate::clip_graph::LiveInput) -> crate::press::Presses;
}

pub(crate) fn definition() -> Definition {
    Definition {
        name: "Control".into(),
        inputs: BTreeMap::from([(
            "index".into(),
            Input {
                rate: Rate::Fixed,
                ..crate::graph::port("Control index", ValueType::Number, None)
            },
        )]),
        outputs: BTreeMap::from([(
            "value".into(),
            Output {
                value_type: ValueType::Number,
                rate: Rate::Frame,
            },
        )]),
        body: Body::Primitive(Primitive::Control),
    }
}
