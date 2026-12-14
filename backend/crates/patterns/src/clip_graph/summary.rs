use super::{ClipGraph, Input, Kind};

impl ClipGraph {
    pub fn summary(&self) -> String {
        let ids = self.ids_in_order();
        let nodes = |kind: Kind| {
            ids.iter()
                .map(|id| &self.nodes[*id])
                .filter(move |node| node.kind == kind)
        };
        let mut parts: Vec<String> = Vec::new();
        for node in nodes(Kind::Space) {
            parts.push(node.setting("kind").unwrap_or("line").to_string());
        }
        for node in nodes(Kind::Time) {
            parts.push(
                match node.inputs.get("every").map(|every| self.resolve(every)) {
                    None if node.inputs.contains_key("on") => "per press".into(),
                    None => continue,
                    Some(Input::Number(every)) => format!("every {every}"),
                    _ => "every varies".into(),
                },
            );
        }
        if nodes(Kind::Random).next().is_some() {
            parts.push("random".into());
        }
        for node in nodes(Kind::Audio) {
            let hz = |name: &str, empty: f64| match node.inputs.get(name).map(|hz| self.resolve(hz))
            {
                Some(Input::Number(hz)) => Some(*hz),
                None => Some(empty),
                _ => None,
            };
            let (empty_low, empty_high) = crate::presets::empty_band();
            parts.push(match (hz("low_hz", empty_low), hz("high_hz", empty_high)) {
                (Some(low), Some(high)) => format!("audio {low}–{high} Hz"),
                _ => "audio".into(),
            });
        }
        let mut seen = std::collections::HashSet::new();
        parts.retain(|part| seen.insert(part.clone()));
        if parts.is_empty() {
            return "still".into();
        }
        parts.join(" · ")
    }
}
