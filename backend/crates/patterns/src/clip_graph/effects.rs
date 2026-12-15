use super::{definition, ClipGraph, Input, InputType, Kind, Unit};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// The inspector reads and edits the named port. Values stay on the node.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectControl {
    pub node: String,
    pub input: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticks: Option<Vec<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snap: Option<Snap>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Snap {
    Musical,
}

impl ClipGraph {
    pub fn prune_controls(&mut self) {
        let mut controls = std::mem::take(&mut self.effect_controls);
        controls.retain(|c| self.accepts_control(c));
        self.effect_controls = controls;
    }

    /// It is the node reference's "Empty" column. `None` where empty means
    /// something no value says: best fit, uniform, one fixture, same as every.
    pub fn editable_default(&self, id: &str, input: &str) -> Option<Input> {
        let node = self.nodes.get(id)?;
        let vector = node.setting("kind") == Some("vector");
        Some(match (node.kind, input) {
            (Kind::Color | Kind::Laser, "color") => Input::Color([1., 1., 1.]),
            (Kind::Color | Kind::Aim | Kind::Strobe | Kind::Laser, "alpha")
            | (Kind::Color | Kind::Laser, "brightness") => Input::Number(1.),
            (Kind::Aim, "direction") => Input::Vector([0., 0.766, -0.643]),
            (Kind::Aim, "target") => Input::Vector([0., 0., 0.]),
            (Kind::Aim, "yaw" | "pitch") => Input::Number(0.),
            (Kind::Strobe, "hz") => Input::Number(10.),
            (Kind::Laser, "count") => Input::Number(crate::laser::DEFAULT_COUNT as f64),
            (Kind::Laser, "x" | "y" | "rotation") => Input::Number(0.),
            (Kind::Laser, "size") => Input::Number(1.),
            (Kind::Time, "delay" | "phase") | (Kind::Space, "at" | "shift") => Input::Number(0.),
            (Kind::Space, "centre") => Input::Vector([0.5; 3]),
            (Kind::Space, "scale") => Input::Number(1.),
            (Kind::Mirror, "at") => Input::Number(0.5),
            (Kind::Random, "glide" | "contrast") => Input::Number(0.),
            (Kind::Audio, "low_hz") => Input::Number(crate::empty_band().0),
            (Kind::Audio, "high_hz") => Input::Number(crate::empty_band().1),
            (Kind::Curve, "shape") => Input::Points(crate::presets().curve("Ramp up")?.clone()),
            (Kind::Curve, "low") if !vector => Input::Number(0.),
            (Kind::Curve, "high") if !vector => Input::Number(1.),
            (Kind::Mask, "soft" | "low") => Input::Number(0.),
            (Kind::Mask, "high") => Input::Number(1.),
            _ => return None,
        })
    }

    fn accepts_control(&self, c: &EffectControl) -> bool {
        let Some(node) = self.nodes.get(&c.node) else {
            return false;
        };
        let def = definition(node.kind);
        let numeric =
            c.range.is_some() || c.ticks.is_some() || c.step.is_some() || c.snap.is_some();
        if let Some(setting) = def.setting(&c.input) {
            return !numeric
                && !setting.options.is_empty()
                && !matches!(node.kind, Kind::Curve | Kind::Control);
        }
        let Some(port) = def.input(&c.input) else {
            return false;
        };
        let default;
        let value = match node.inputs.get(&c.input) {
            Some(v) => v,
            None => {
                default = self.editable_default(&c.node, &c.input);
                let Some(v) = default.as_ref() else {
                    return false;
                };
                v
            }
        };
        if matches!(value, Input::Wire(_) | Input::List(_)) {
            return false;
        }
        if !matches!(
            port.ty,
            InputType::Number
                | InputType::Constant
                | InputType::Bound
                | InputType::Color
                | InputType::Vector
                | InputType::Gradient
                | InputType::Shape
        ) {
            return false;
        }
        if !numeric {
            return true;
        }
        if !matches!(value, Input::Number(_)) {
            return false;
        }
        let mut ports = vec![port];
        if node.kind == Kind::Value {
            for (id, input, _) in self.asked(&c.node) {
                if let Some(d) = definition(self.nodes[id].kind).input(input) {
                    ports.push(d)
                }
            }
        }
        let valid = |v: f64| v.is_finite() && ports.iter().all(|p| p.in_range(v));
        if let Some([a, b]) = c.range {
            if !valid(a) || !valid(b) || a >= b || !(b - a).is_finite() {
                return false;
            }
        }
        if [c.step.is_some(), c.snap.is_some(), c.ticks.is_some()]
            .into_iter()
            .filter(|b| *b)
            .count()
            > 1
        {
            return false;
        }
        if let Some(t) = &c.ticks {
            return (2..=128).contains(&t.len())
                && t.windows(2).all(|w| w[0] < w[1])
                && t.iter()
                    .all(|&v| valid(v) && c.range.is_none_or(|[a, b]| (a..=b).contains(&v)));
        }
        if let Some(step) = c.step {
            return step.is_finite() && step > 0.;
        }
        c.snap.is_none()
            || (ports.iter().any(|p| p.unit == Some(Unit::Beats))
                && c.range.is_none_or(|[a, _]| a > 0.))
    }

    pub(super) fn check_controls(&self) -> Result<()> {
        let mut seen = BTreeSet::new();
        let title = |s: &str| {
            !s.trim().is_empty() && s.chars().count() <= 64 && !s.chars().any(char::is_control)
        };
        for c in &self.effect_controls {
            if !title(&c.label)
                || !c.section.as_deref().is_none_or(title)
                || !seen.insert((&c.node, &c.input))
                || !self.accepts_control(c)
            {
                return Err(Error(format!("graph: invalid effect control {:?} on {}.{}. Expose a unique literal input or choice setting with a valid range and at most one snapping rule.",c.label,c.node,c.input)));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn controls_are_optional_and_reference_live_inputs() {
        let mut g = crate::presets().clip("Pulse").unwrap().graph.clone();
        assert!(serde_json::to_value(ClipGraph::default())
            .unwrap()
            .get("effect_controls")
            .is_none());
        let id = g
            .nodes
            .iter()
            .find(|(_, n)| n.kind == Kind::Time)
            .unwrap()
            .0
            .clone();
        g.effect_controls=serde_json::from_value(json!([{"node":id,"input":"every","label":"Period","range":[0.125,8],"snap":"musical"}])).unwrap();
        g.check().unwrap();
        let saved = serde_json::to_string(&g).unwrap();
        assert_eq!(serde_json::from_str::<ClipGraph>(&saved).unwrap(), g);
        g.effect_controls[0].step = Some(0.5);
        assert!(g.check().is_err());
        g.effect_controls[0].step = None;
        g.effect_controls[0].node = "missing".into();
        assert!(g.check().is_err());
    }
}
