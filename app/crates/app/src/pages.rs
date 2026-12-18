use luma_core::Luma;
use rune::{Cx, El};

pub fn rig(s: &Luma, cx: &mut Cx<Luma>) -> El {
    luma_rig::view(s, cx, luma_stage::elements)
}

pub fn arrange(s: &Luma, cx: &mut Cx<Luma>) -> El {
    luma_arrange::view(s, cx)
}

pub fn live(s: &Luma, cx: &mut Cx<Luma>) -> El {
    luma_live::view(s, cx)
}

pub fn deck_panel(s: &Luma, cx: &mut Cx<Luma>) -> Option<El> {
    luma_live::deck_panel(s, cx)
}

pub fn live_controls_height(s: &Luma) -> Option<f32> {
    luma_live::controls_height(s)
}

pub fn track_list(s: &Luma, cx: &mut Cx<Luma>) -> El {
    luma_library::track_list(s, cx)
}

pub fn agent_panel(s: &Luma, cx: &mut Cx<Luma>) -> El {
    luma_chat::agent_panel(s, cx)
}

pub fn stage_pane(s: &Luma, cx: &mut Cx<Luma>) -> Option<El> {
    luma_stage::stage_pane(s, cx)
}

pub fn settings(s: &Luma, cx: &mut Cx<Luma>) -> El {
    luma_settings::view(s, cx)
}

pub fn gate(s: &Luma, cx: &mut Cx<Luma>) -> El {
    if s.shell.gate == Some(luma_core::shell::Gate::UpdateRequired) {
        return luma_settings::required(s, cx);
    }
    luma_onboarding::gate(s, cx)
}

pub fn welcome(s: &Luma, cx: &mut Cx<Luma>) -> El {
    luma_onboarding::welcome_page(s, cx).unwrap_or_else(rune::el)
}

pub fn welcoming(s: &Luma) -> bool {
    luma_onboarding::welcoming(s)
}

pub fn welcome_sign_out(s: &Luma, cx: &mut Cx<Luma>) -> El {
    luma_onboarding::welcome_sign_out(s, cx)
}

pub fn track_tabs(s: &Luma, cx: &mut Cx<Luma>) -> Option<El> {
    luma_arrange::track_tabs(s, cx)
}

pub fn venue_crumb(s: &Luma, cx: &mut Cx<Luma>) -> El {
    luma_onboarding::venue_crumb(s, cx)
}

pub fn status_left(s: &Luma, _cx: &mut Cx<Luma>) -> Vec<El> {
    luma_settings::update_item(s).into_iter().collect()
}

pub fn status_right(s: &Luma, cx: &mut Cx<Luma>) -> Vec<El> {
    luma_rig::footer_items(s, cx)
}
