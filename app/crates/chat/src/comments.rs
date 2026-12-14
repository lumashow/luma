use luma_core::Luma;
use luma_lib::agent::Comment;
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role as NodeRole};
use luma_ui::{Enabled, float};
use rune::{El, ScrollSpec, col, row, text};

use crate::theme::{self, Theme};
use crate::{PanelKey, panel_mut};

/// Capped so that a long pass of feedback leaves the conversation in view.
const MAX_HEIGHT: f32 = 200.0;

#[derive(Default)]
pub struct Waiting {
    /// A press answers the frame it was drawn in, and the list may have changed
    /// since, so a place in it names nothing.
    comments: Vec<(u64, Comment)>,
    next: u64,
}

impl Waiting {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.comments.is_empty()
    }

    #[must_use]
    pub fn all(&self) -> Vec<Comment> {
        self.comments
            .iter()
            .map(|(_, comment)| comment.clone())
            .collect()
    }

    pub fn add(&mut self, comment: Comment) {
        let named = self.named(comment);
        self.comments.push(named);
    }

    /// What a message took and never delivered was written before anything
    /// waiting now.
    pub fn give_back(&mut self, comments: Vec<Comment>) {
        let named: Vec<_> = comments.into_iter().map(|one| self.named(one)).collect();
        self.comments.splice(0..0, named);
    }

    pub fn clear(&mut self) {
        self.comments.clear();
    }

    pub(crate) fn remove(&mut self, id: u64) {
        self.comments.retain(|(one, _)| *one != id);
    }

    fn named(&mut self, comment: Comment) -> (u64, Comment) {
        self.next += 1;
        (self.next, comment)
    }
}

pub fn list(waiting: &Waiting, key: &PanelKey, theme: &Theme) -> Option<El> {
    if waiting.is_empty() {
        return None;
    }
    let mut rows = col().padding(theme::SPACE_XS);
    for (ix, (id, comment)) in waiting.comments.iter().enumerate() {
        rows = rows.child(comment_row(ix, *id, comment, key, theme));
    }
    Some(
        col()
            .pt(theme::SPACE_MD)
            // Sent comments are gone from the message's first frame; a fade
            // would keep them listed as waiting beside the reply.
            .transition(rune::Transition::none())
            .child(float::frosted_card(
                col()
                    .key(format!("{}/comments", key.scope()))
                    .max_h(MAX_HEIGHT)
                    .scroll(ScrollSpec::default())
                    .child(rows),
            )),
    )
}

fn comment_row(ix: usize, id: u64, comment: &Comment, key: &PanelKey, theme: &Theme) -> El {
    let place = comment.place();
    let name = format!("Comment {}: {place}: {}", ix + 1, comment.text);
    let key = key.clone();
    let remove = luma_ui::icon_button(IconName::Close, Enabled::Yes)
        .key(format!("{}/comment-remove/{id}", key.scope()))
        .on_press(move |s: &mut Luma| {
            if let Some(panel) = panel_mut(s, &key) {
                panel.comments.remove(id);
            }
        })
        .agent_node(NodeRole::Button, format!("Remove comment {}", ix + 1));
    row()
        .items_start()
        .gap(theme::SPACE_SM)
        .pl(theme::SPACE_SM)
        .py(theme::SPACE_XS)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .child(
                    text(place)
                        .font(crate::transcript::style(11.0, 16.0, 400.0))
                        .color(theme.text_muted)
                        .truncate(),
                )
                .child(
                    text(comment.text.clone())
                        .font(crate::transcript::style(13.0, 18.0, 400.0))
                        .color(theme.text)
                        .wrap()
                        .max_lines(2),
                )
                .agent_node(NodeRole::Text, name),
        )
        .child(remove.el())
}

#[cfg(test)]
mod tests {
    use super::*;
    use luma_lib::agent::EditorState;

    fn comment(text: &str) -> Comment {
        Comment {
            text: text.into(),
            ..Comment::at(EditorState::capture(0.0, None, [], None))
        }
    }

    #[test]
    fn a_stale_remove_takes_its_own_comment_and_no_other() {
        let mut waiting = Waiting::default();
        waiting.add(comment("first"));
        waiting.add(comment("last"));
        let (last, _) = waiting.comments[1];
        waiting.give_back(vec![comment("sent")]);
        waiting.remove(last);
        waiting.remove(last);
        let left: Vec<_> = waiting.all().into_iter().map(|one| one.text).collect();
        assert_eq!(left, ["sent", "first"]);
    }
}
