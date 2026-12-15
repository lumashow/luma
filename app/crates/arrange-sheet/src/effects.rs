//! Arrange's effect inspector shares fields and edits with the graph canvas.
use crate::{
    HostRef, Menu, State, edit, graph, graph_live, graph_view, sentence_case, sync, view,
    with_sheet,
};
use luma_core::Luma;
use luma_patterns::clip_graph::{ClipGraph, EffectControl, Input, Unit, definition, grid};
use luma_ui::icons::IconName;
use luma_ui::{
    Enabled, float, fonts, ladder,
    node::{AgentNode as _, Role},
    slider,
};
use rune::{El, Phase, Tx, col, row};

const CHEVRON: f32 = 10.;
const HEADER_GAP: f32 = 4.;
const INDENT: f32 = CHEVRON + HEADER_GAP;

pub fn inspector(
    host: HostRef,
    s: &Luma,
    footer: El,
    open: impl Fn(&mut Luma, &mut Tx) + 'static,
) -> El {
    let mut panel = col()
        .key("effect-controls")
        .w_full()
        .h_full()
        .min_h(0.)
        .fill(ladder::background())
        .px(8.)
        .py(10.)
        .gap(8.);
    let count = host.count(s);
    let subject = host.subject(s).filter(|_| count == 1);
    let title = subject.as_ref().map_or("Inspector", |v| v.name);
    let mut header = row()
        .key("inspector/header")
        .w_full()
        .items_center()
        .gap(6.)
        .child(
            view::words(title, 14., fonts::MEDIUM, ladder::foreground())
                .grow(1.)
                .min_w(0.)
                .truncate(),
        );
    if let Some(subject) = &subject {
        let toggle = host.clone();
        header = header.child(
            luma_ui::icon_button(IconName::Gear, Enabled::Yes)
                .key("effect-options")
                .on_press_tx(move |s: &mut Luma, _| view::toggle_menu(&toggle, s, Menu::Effect))
                .el()
                .agent_node(Role::Button, "Effect options"),
        );
        if host
            .sheet(s)
            .is_some_and(|sheet| sheet.open == Some(Menu::Effect))
        {
            let (close, choose) = (host.clone(), host.clone());
            let mut menu = float::popover_card().w(156.);
            if !subject.graph.effect_controls.is_empty() {
                let modify = host.clone();
                menu = menu.child(
                    float::menu_row(float::RowState::Rest, "modify-effect-controls")
                        .child(float::row_label("Modify controls"))
                        .on_press_tx(move |s: &mut Luma, tx| {
                            with_sheet(&modify, s, |sheet| sheet.open = None);
                            s.emit(
                                luma_core::Event::SuggestToAgent(
                                    "Make the selected effect’s controls ".into(),
                                ),
                                tx,
                            );
                        })
                        .agent_node(Role::Button, "Modify controls"),
                );
            }
            let menu = menu.child(
                float::menu_row(float::RowState::Rest, "edit-effect-graph")
                    .child(float::row_label("Edit graph"))
                    .on_press_tx(move |s: &mut Luma, tx| {
                        with_sheet(&choose, s, |sheet| sheet.open = None);
                        open(s, tx);
                    })
                    .agent_node(Role::Button, "Edit graph"),
            );
            float::mount(float::anchored_below_end(
                "effect-options-menu",
                "effect-options",
                float::Dismiss::on_press_out(move |s: &mut Luma, _| {
                    with_sheet(&close, s, |sheet| sheet.open = None)
                }),
                menu,
            ));
        }
    }
    panel = panel.child(header);
    let Some(subject) = subject else {
        return panel.child(luma_ui::caption(if count > 1 {
            "Select one clip to inspect"
        } else {
            "Select a clip to inspect"
        }));
    };
    let graph = subject.graph;
    if crate::stale(&host, s) {
        s.handle().update_if(move |s, tx| {
            sync(&host, s, tx);
            true
        });
        return panel;
    }
    let Some(sheet) = host.sheet(s) else {
        return panel;
    };
    let Some(built) = sheet.built.as_ref() else {
        return panel;
    };
    let Some(fields) = built.controls.as_ref() else {
        return panel;
    };
    let viewport = col()
        .key(format!("effects/{}", subject.id))
        .w_full()
        .grow(1.)
        .min_h(0.)
        .scroll(Default::default())
        .scroll_edge_fade(20.);
    let mut list = col()
        .w_full()
        .animated_changes()
        .growth(rune::GrowthSpec::default())
        .gap(8.)
        .pb(12.);
    let mut effect = col().w_full().gap(8.);
    if graph.effect_controls.is_empty() {
        let prompt = format!(
            "Create Effect Controls for the clip {:?} (id {}). Expose useful parameters with natural labels and ranges. Keep the effect's values, wiring and appearance unchanged.",
            subject.name, subject.id
        );
        effect = effect
            .child(luma_ui::caption("This effect has no controls yet."))
            .child(
                luma_ui::button("Generate controls", Enabled::Yes)
                    .key("generate-effect-controls")
                    .on_press_tx(move |s: &mut Luma, tx| {
                        s.emit(luma_core::Event::SuggestToAgent(prompt.clone()), tx);
                    })
                    .el()
                    .agent_node(Role::Button, "Generate controls"),
            );
    }
    let mut sections = Vec::new();
    if graph.effect_controls.iter().any(|c| c.section.is_none()) {
        sections.push(None);
    }
    for c in &graph.effect_controls {
        if !sections.contains(&c.section.as_deref()) {
            sections.push(c.section.as_deref())
        }
    }
    for section in sections {
        if let Some(name) = section {
            let (next, folded) =
                section_header(effect, &host, sheet, name, format!("effect/{name}"));
            effect = next;
            if folded {
                continue;
            }
        }
        let mut controls = col().w_full().gap(8.);
        for c in graph
            .effect_controls
            .iter()
            .filter(|c| c.section.as_deref() == section)
        {
            let key = (c.node.clone(), c.input.clone());
            if let Some(field) = fields.fields.get(&key) {
                if let graph::Field::Number(number) = field {
                    let reading =
                        graph_view::number_editor(&host, graph, &c.node, &c.input, number)
                            .inline(88.);
                    let mut group = col().w_full().gap(3.).child(
                        row()
                            .w_full()
                            .items_center()
                            .gap(6.)
                            .child(graph_view::label_text(&c.label).grow(1.).min_w(0.))
                            .child(reading),
                    );
                    if let Some(scale) = Scale::new(c, graph)
                        && let Some(Input::Number(value)) = edit::shown(graph, &c.node, &c.input)
                    {
                        group = group.child(slider(&host, subject.id, c, value, scale));
                    }
                    controls = controls.child(group);
                } else {
                    controls = controls.child(graph_view::control_field(
                        &host, s, graph, &c.node, &c.input, &c.label, field,
                    ));
                }
            } else if let Some(control) = choice(&host, sheet, graph, c) {
                controls = controls.child(control);
            }
        }
        effect = effect.child(if section.is_some() {
            controls.pl(INDENT)
        } else {
            controls
        });
    }

    let selection = row()
        .w_full()
        .child(view::selection_select(&host, s, sheet));
    let mut timing = col().w_full().gap(3.);
    let mut compositing = col().w_full().gap(3.).child(property_row(
        "Blend",
        view::blend_select(&host, sheet, built),
    ));
    for (p, number, _) in &built.properties {
        let p = *p;
        let lens = host.clone();
        let primary = built.primary.clone();
        let update = host.clone();
        let id = built.primary.clone();
        let field = number
            .view(move |s: &mut Luma| {
                let state = crate::sheet_of(&lens, s);
                state
                    .built
                    .as_mut()
                    .filter(|b| b.primary == primary)
                    .and_then(|b| b.properties.iter_mut().find(|(key, _, _)| *key == p))
                    .map(|(_, field, _)| field)
                    .unwrap_or(&mut state.spares.number)
            })
            .on_commit(move |s, value, tx| {
                if update.count(s) == 1 && update.subject(s).is_some_and(|sub| sub.id == id) {
                    crate::flush_now(&update, s, tx);
                    update.set_property(s, p, value, tx);
                    sync(&update, s, tx);
                }
            })
            .inline(112.);
        let line = property_row(p.label(), field);
        if p == Property::Opacity {
            let h = host.clone();
            let clip = built.primary.clone();
            compositing = compositing.child(line).child(
                slider::detent_fader((number.value() / 100.) as f32, 0, ladder::accent())
                    .key("inspector/opacity")
                    .w_full()
                    .h(18.)
                    .cursor(rune::Cursor::Pointer)
                    .on_drag(move |s: &mut Luma, d: &mut rune::Drag, tx: &mut Tx| {
                        if h.count(s) != 1 || h.subject(s).is_none_or(|sub| sub.id != clip) {
                            return;
                        }
                        if d.phase == Phase::Down || d.phase == Phase::Up {
                            crate::flush_now(&h, s, tx);
                        }
                        if d.phase != Phase::Up {
                            h.set_property(
                                s,
                                p,
                                (f64::from(slider::detent_fraction(d.x, d.w)) * 100.).round(),
                                tx,
                            );
                        }
                    })
                    .agent_node(Role::Slider, "Opacity"),
            );
        } else {
            timing = timing.child(line);
        }
    }
    for (name, body) in [
        ("Selection", selection),
        ("Effect", effect),
        ("Compositing", compositing),
        ("Timing", timing),
    ] {
        list = section(list, &host, sheet, name, body);
    }
    if let Some(err) = &sheet.error {
        panel = panel.child(luma_ui::caption(err.clone()))
    }
    panel
        .child(viewport.child(list))
        .child(footer)
        .agent_node(Role::Card, "Inspector")
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Property {
    Start,
    Duration,
    FadeIn,
    FadeOut,
    Opacity,
}

impl Property {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Start => "Start",
            Self::Duration => "Duration",
            Self::FadeIn => "Fade in",
            Self::FadeOut => "Fade out",
            Self::Opacity => "Opacity",
        }
    }
}

fn property_row(label: &str, value: El) -> El {
    row()
        .w_full()
        .items_center()
        .gap(8.)
        .child(graph_view::label_text(label).grow(1.))
        .child(value)
}

fn section(list: El, host: &HostRef, sheet: &State, name: &str, body: El) -> El {
    let card = col()
        .key(format!("inspector/card/{name}"))
        .fold_glide(luma_ui::motion::COLLAPSE)
        .w_full()
        .fill(ladder::stripe())
        .radius(10.)
        .px(10.)
        .py(7.)
        .gap(5.);
    let (card, folded) = section_header(card, host, sheet, name, name.to_owned());
    list.child(if folded { card } else { card.child(body) })
}

fn section_header(list: El, host: &HostRef, sheet: &State, name: &str, key: String) -> (El, bool) {
    let folded = sheet.folded.contains(&key);
    let nested = key.starts_with("effect/");
    let (h, n) = (host.clone(), key.clone());
    let trigger = format!("effects/section/{key}");
    let label = view::words(
        name,
        12.,
        fonts::MEDIUM,
        if nested {
            ladder::muted_foreground()
        } else {
            ladder::foreground()
        },
    )
    .truncate();
    let arrow = IconName::ChevronRight
        .el(CHEVRON)
        .color(ladder::muted_foreground())
        .rotate(if folded {
            0.
        } else {
            std::f32::consts::FRAC_PI_2
        })
        .rotate_motion(luma_ui::motion::COLLAPSE);
    let head = row()
        .w_full()
        .items_center()
        .gap(HEADER_GAP)
        .h(20.)
        .cursor(rune::Cursor::Pointer)
        .child(label.grow(1.))
        .child(arrow);
    let list = list.child(
        head.key(trigger.clone())
            .expanded(!folded)
            .on_press_tx(move |s: &mut Luma, tx| {
                tx.keep_on_screen(trigger.clone());
                with_sheet(&h, s, |sheet| {
                    if !sheet.folded.remove(&n) {
                        sheet.folded.insert(n.clone());
                    }
                })
            })
            .agent_node(Role::Button, name.to_owned()),
    );
    (list, folded)
}

fn choice(host: &HostRef, sheet: &State, graph: &ClipGraph, c: &EffectControl) -> Option<El> {
    let node = graph.nodes.get(&c.node)?;
    let setting = definition(node.kind).setting(&c.input)?;
    let options = setting.options;
    let current = node.setting(&c.input).unwrap_or(setting.default);
    let (h, id, name) = (host.clone(), c.node.clone(), c.input.clone());
    let set = move |s: &mut Luma, i: usize, tx: &mut Tx| {
        with_sheet(&h, s, |sheet| sheet.open = None);
        graph_live(&h, s, tx, |g| edit::set_setting(g, &id, &name, options[i]));
    };
    let key = format!("effects/{}/{}", c.node, c.input);
    let title = graph_view::label_text(&c.label);
    if options == ["no", "yes"] {
        let on = current == "yes";
        return Some(
            row()
                .key(key)
                .w_full()
                .items_center()
                .child(title.grow(1.))
                .child(float::switch(if on { 1. } else { 0. }))
                .on_press_tx(move |s: &mut Luma, tx| set(s, usize::from(!on), tx))
                .agent_node(Role::Button, c.label.clone()),
        );
    }
    let control = if options.len() <= 3 {
        let mut track = float::segmented().w_full();
        for (i, option) in options.iter().enumerate() {
            let pick = set.clone();
            track = track.child(
                float::segment(
                    sentence_case(option),
                    current == *option,
                    format!("{key}/{option}"),
                )
                .on_press_tx(move |s: &mut Luma, tx| pick(s, i, tx))
                .agent_node(Role::Button, sentence_case(option)),
            );
        }
        track
    } else {
        let names: Vec<_> = options.iter().map(|v| sentence_case(v)).collect();
        let menu = Menu::Source(graph::menu_key(&c.node, &c.input));
        let toggle = host.clone();
        luma_ui::arg::select::luma_arg_select(
            key,
            &sentence_case(current),
            &names.iter().map(String::as_str).collect::<Vec<_>>(),
            view::menu_visibility(sheet, menu),
            move |s: &mut Luma, _| view::toggle_menu(&toggle, s, menu),
            set,
        )
    };
    if options.len() > 3 {
        Some(
            row()
                .w_full()
                .gap(8.)
                .items_center()
                .child(title.grow(1.).min_w(0.))
                .child(control),
        )
    } else {
        Some(col().gap(4.).w_full().child(title).child(control))
    }
}

struct Scale {
    lo: f64,
    hi: f64,
    ticks: Vec<f64>,
    step: Option<f64>,
}

impl Scale {
    fn new(c: &EffectControl, g: &ClipGraph) -> Option<Self> {
        let spec = edit::spec(g, &c.node, &c.input)?;
        let mut ticks = c.ticks.clone().unwrap_or_default();
        let musical = c.snap.is_some()
            || (spec.unit == Some(Unit::Beats)
                && c.input != "delay"
                && c.step.is_none()
                && ticks.is_empty());
        let [lo, hi] = if let (Some(&lo), Some(&hi)) = (ticks.first(), ticks.last()) {
            [lo, hi]
        } else if let Some(range) = c.range {
            range
        } else if musical {
            [grid::SMALLEST_BEAT, 16.]
        } else if spec.range[1] - spec.range[0] <= 1000. {
            spec.range
        } else {
            return None;
        };
        if musical && lo > 0. {
            ticks.push(lo);
            ticks.extend(
                (-5..=20)
                    .map(|i| 2f64.powi(i))
                    .filter(|&v| v > lo && v < hi),
            );
            ticks.push(hi);
        }
        Some(Self {
            lo,
            hi,
            ticks,
            step: c.step.or((spec.unit == Some(Unit::Points)).then_some(1.)),
        })
    }

    fn fraction(&self, v: f64) -> f64 {
        if self.ticks.is_empty() {
            return ((v - self.lo) / (self.hi - self.lo)).clamp(0., 1.);
        }
        let n = self.ticks.len() - 1;
        let i = self.ticks.partition_point(|&x| x < v).clamp(1, n);
        let a = self.ticks[i - 1];
        ((i - 1) as f64 + ((v - a) / (self.ticks[i] - a)).clamp(0., 1.)) / n as f64
    }

    fn value(&self, t: f64, fine: bool) -> f64 {
        let t = t.clamp(0., 1.);
        if !self.ticks.is_empty() {
            let x = t * (self.ticks.len() - 1) as f64;
            if !fine {
                return self.ticks[x.round() as usize];
            }
            let i = (x as usize).min(self.ticks.len() - 2);
            return self.ticks[i] + (x - i as f64) * (self.ticks[i + 1] - self.ticks[i]);
        }
        let offset = t * (self.hi - self.lo);
        (self.lo
            + self
                .step
                .map_or(offset, |step| (offset / step).round() * step))
        .min(self.hi)
    }
}

fn slider(host: &HostRef, clip: &str, c: &EffectControl, current: f64, scale: Scale) -> El {
    let (host, id, input, clip) = (
        host.clone(),
        c.node.clone(),
        c.input.clone(),
        clip.to_owned(),
    );
    slider::detent_fader(
        scale.fraction(current) as f32,
        scale.ticks.len(),
        ladder::accent(),
    )
    .key(format!("effects/{}/{}", c.node, c.input))
    .w_full()
    .h(18.)
    .cursor(rune::Cursor::Pointer)
    .on_drag(move |s: &mut Luma, d: &mut rune::Drag, tx: &mut Tx| {
        if host.count(s) != 1 || host.subject(s).is_none_or(|sub| sub.id != clip) {
            return;
        }
        if d.phase == Phase::Down {
            crate::flush_now(&host, s, tx);
        }
        if d.phase == Phase::Up {
            crate::flush_now(&host, s, tx);
            return;
        }
        let Some(subject) = host.subject(s) else {
            return;
        };
        let Some(node) = subject.graph.nodes.get(&id) else {
            return;
        };
        let v = grid::snap(
            node.kind,
            &input,
            scale.value(
                f64::from(slider::detent_fraction(d.x, d.w)),
                tx.mods().shift,
            ),
        );
        let first = host.sheet(s).is_some_and(|sheet| !sheet.owes_write());
        let result = host.live(
            s,
            first,
            &mut |clip| edit::set_input(&mut clip.graph, &id, &input, Some(Input::Number(v))),
            tx,
        );
        with_sheet(&host, s, |sheet| {
            sheet.burst |= result.changed;
            sheet.error = result.refused;
        });
        sync(&host, s, tx);
    })
    .agent_node(Role::Slider, c.label.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uneven_ticks_have_equal_travel_and_fine_drag_interpolates() {
        let scale = Scale {
            lo: 0.25,
            hi: 4.,
            ticks: vec![0.25, 1., 4.],
            step: None,
        };
        assert_eq!(scale.value(0.5, false), 1.);
        assert_eq!(scale.value(0.68, false), 1.);
        assert_eq!(scale.value(0.75, true), 2.5);
        assert_eq!(scale.fraction(2.5), 0.75);
    }
}
