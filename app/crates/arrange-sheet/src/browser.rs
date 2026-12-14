use std::collections::HashMap;
use std::rc::Rc;

use luma_arrange_doc::Preview;
use luma_core::Luma;
use luma_patterns::ClipPreset;
use luma_ui::text_input::TextInput;
use rune::Tx;

use crate::{with_sheet, HostRef};

/// As long as a placed preset, so the strip a drag carries onto the
/// timeline is the clip it will make.
pub const THUMB_BEATS: f64 = 16.;

pub(crate) struct State {
    pub search: TextInput,
    pub stand_ins: Option<Rc<HashMap<String, Preview>>>,
    stand_ins_asked: bool,
    pub hovered: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            search: TextInput::search("Search presets…"),
            stand_ins: None,
            stand_ins_asked: false,
            hovered: None,
        }
    }
}

impl State {
    pub(crate) fn query(&self) -> &str {
        self.search.text()
    }
}

#[derive(Clone, Copy)]
pub struct PresetDrag(pub &'static ClipPreset);

pub(crate) fn stale(browser: &State) -> bool {
    !browser.stand_ins_asked
}

pub(crate) fn sync(host: &HostRef, s: &mut Luma, _tx: &mut Tx) {
    let Some(sheet) = host.sheet_mut(s) else {
        return;
    };
    if std::mem::replace(&mut sheet.browser.stand_ins_asked, true) {
        return;
    }
    let host = host.clone();
    let work = async move {
        luma_patterns::presets()
            .clips
            .iter()
            .filter_map(|preset| {
                let row =
                    luma_lib::services::graph_scores::stand_in_strip(&preset.graph, THUMB_BEATS)
                        .ok()?;
                Some((key(preset), row))
            })
            .collect::<HashMap<_, _>>()
    };
    s.spawn(work, move |s, rows, _| {
        let strips = rows
            .into_iter()
            .filter_map(|(key, row)| Some((key, Preview::decode(row)?)))
            .collect();
        with_sheet(&host, s, |sheet| {
            sheet.browser.stand_ins = Some(Rc::new(strips));
        });
    });
}

pub(crate) fn stand_in(browser: &State, preset: &ClipPreset) -> Option<Preview> {
    browser.stand_ins.as_ref()?.get(&key(preset)).cloned()
}

pub(crate) fn leave(browser: &mut State) {
    browser.hovered = None;
}

/// A preset's name is unique across kinds.
pub(crate) fn key(preset: &ClipPreset) -> String {
    preset.name.clone()
}

pub(crate) fn matching(query: &str) -> Vec<&'static ClipPreset> {
    let query = query.trim().to_lowercase();
    luma_patterns::presets()
        .clips
        .iter()
        .filter(|preset| {
            preset.name.to_lowercase().contains(&query)
                || preset.output_kind().label().to_lowercase().contains(&query)
        })
        .collect()
}

pub(crate) fn grouped(query: &str) -> Vec<(&'static str, Vec<&'static ClipPreset>)> {
    let mut groups: Vec<(&'static str, Vec<&'static ClipPreset>)> = Vec::new();
    for preset in matching(query) {
        let form = preset.output_kind().label();
        match groups.iter_mut().find(|(name, _)| *name == form) {
            Some((_, presets)) => presets.push(preset),
            None => groups.push((form, vec![preset])),
        }
    }
    groups
}

pub(crate) fn hover(
    host: &HostRef,
    s: &mut Luma,
    preset: &'static ClipPreset,
    over: bool,
    tx: &mut Tx,
) {
    let name = key(preset);
    with_sheet(host, s, |sheet| {
        let hovered = &mut sheet.browser.hovered;
        if over {
            *hovered = Some(name);
        } else if hovered.as_deref() == Some(name.as_str()) {
            *hovered = None;
        }
    });
    host.hover_preset(s, preset, over, tx);
}

#[cfg(test)]
mod tests {
    use super::{grouped, matching};

    #[test]
    fn a_query_matches_a_preset_or_its_output() {
        let names = |query: &str| -> Vec<&str> {
            matching(query).iter().map(|p| p.name.as_str()).collect()
        };
        assert_eq!(names("ballyhoo"), ["Ballyhoo"]);
        let chases = names("chase");
        assert!(chases.contains(&"Chase") && chases.contains(&"Stepped chase"));
        assert!(!chases.contains(&"Wash"));
        // The output's name matches too: every aim preset is an Aim.
        assert!(names("aim").contains(&"Sweep"));
        assert_eq!(matching("").len(), luma_patterns::presets().clips.len());
        assert!(matching("no such preset").is_empty());
    }

    #[test]
    fn presets_group_by_output_in_shipped_order() {
        let kinds: Vec<&str> = grouped("").iter().map(|(kind, _)| *kind).collect();
        assert_eq!(kinds, ["Color", "Aim", "Strobe", "Laser"]);
        let color = &grouped("")[0].1;
        assert_eq!(color.first().map(|p| p.name.as_str()), Some("Wash"));
    }
}
