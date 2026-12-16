//! How linked chats are shown: children under their parent in the sidebar, the parent's
//! summary of what its children are doing, and the "Started by" line in a child.
use super::*;

/// A sidebar entry: the chat, and whether it is listed under its parent.
pub(crate) struct ListedChat {
    pub chat: Chat,
    pub nested: bool,
}

/// `chats` in their sidebar order, with each linked chat moved directly under its parent.
/// A chat is nested only when its parent is in the same list (the same group, not archived);
/// otherwise it keeps its own place, un-nested.
pub(crate) fn nest(chats: Vec<Chat>, parents: &HashMap<Uuid, Uuid>) -> Vec<ListedChat> {
    let present: HashSet<Uuid> = chats.iter().map(|c| c.id).collect();
    let nested = |chat: &Chat| {
        parents
            .get(&chat.id)
            .is_some_and(|parent| *parent != chat.id && present.contains(parent))
    };
    let (children, top): (Vec<_>, Vec<_>) = chats.into_iter().partition(nested);
    let mut listed = Vec::with_capacity(top.len() + children.len());
    for chat in top {
        let id = chat.id;
        listed.push(ListedChat {
            chat,
            nested: false,
        });
        listed.extend(
            children
                .iter()
                .filter(|child| parents.get(&child.id) == Some(&id))
                .map(|child| ListedChat {
                    chat: child.clone(),
                    nested: true,
                }),
        );
    }
    listed
}

/// What a parent's children are doing, for its sidebar row: "2 waiting for you" wins over
/// "1 linked chat working", since only the first needs the user.
pub(crate) fn children_caption(activities: &[Activity]) -> Option<(String, bool)> {
    let waiting = activities
        .iter()
        .filter(|a| **a == Activity::Waiting)
        .count();
    let working = activities.len() - waiting;
    if waiting > 0 {
        Some((format!("{waiting} waiting for you"), true))
    } else if working > 0 {
        let noun = if working == 1 { "chat" } else { "chats" };
        Some((format!("{working} linked {noun} working"), false))
    } else {
        None
    }
}

impl ChatsView {
    /// What a chat's turn is doing now, whether or not the chat has a view.
    pub(crate) fn chat_activity(&self, id: Uuid) -> Option<Activity> {
        if self.offers.contains_key(&id) {
            return Some(Activity::Waiting);
        }
        match self.states.get(&id) {
            Some(s) => match s.activity {
                Some(a) if s.pending.is_none() || a == Activity::Waiting => Some(a),
                // A deferred question stays open after its turn ends and still waits.
                None if s.pending.is_some() => Some(Activity::Waiting),
                _ => None,
            },
            // A chat nobody opened, such as one an agent started, can still be working.
            None => self.background.get(&id).map(|turn| turn.shown()),
        }
    }

    /// The chat that started `id`, if it is still there and not archived.
    pub(crate) fn linked_parent(&self, id: Uuid) -> Option<&Chat> {
        let parent = self.parents.get(&id)?;
        self.chats
            .iter()
            .find(|c| c.id == *parent && c.archived_at.is_none())
    }

    /// The activity of each unarchived chat `parent` started.
    pub(crate) fn children_activity(&self, parent: Uuid) -> Vec<Activity> {
        self.parents
            .iter()
            .filter(|(_, p)| **p == parent)
            .filter(|(child, _)| {
                self.chats
                    .iter()
                    .any(|c| c.id == **child && c.archived_at.is_none())
            })
            .filter_map(|(child, _)| self.chat_activity(*child))
            .collect()
    }

    /// "Started by <parent>" at the top of a linked chat; opens the parent.
    pub(crate) fn render_started_by(
        &self,
        id: Uuid,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let parent = self.linked_parent(id)?;
        let parent_id = parent.id;
        let title = self.display_title(parent);
        Some(
            div()
                .flex_shrink_0()
                .w_full()
                .px(self.content_inset)
                .pt_2()
                .flex()
                .justify_center()
                .child(
                    row()
                        .w_full()
                        .max_w(px(800.))
                        .gap_1()
                        .text_size(px(12.))
                        .text_color(rgb(MUTED))
                        .child(icon("link").size(px(12.)).text_color(rgb(MUTED)))
                        .child("Started by")
                        .child(
                            div()
                                .id(element_id("started-by", id))
                                .debug_selector(|| "started-by".into())
                                .min_w(px(0.))
                                .truncate()
                                .text_color(rgb(ACCENT))
                                .cursor_pointer()
                                .hover(|s| s.underline())
                                .tooltip(hint("Open the chat that started this one"))
                                .child(title)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_chat(parent_id, None, cx)
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat(n: u128) -> Chat {
        Chat {
            id: Uuid::from_u128(n),
            title: format!("chat {n}"),
            created_at: chrono::Utc::now(),
            binding: None,
            archived_at: None,
        }
    }

    fn order(listed: &[ListedChat]) -> Vec<(u128, bool)> {
        listed
            .iter()
            .map(|l| (l.chat.id.as_u128(), l.nested))
            .collect()
    }

    #[test]
    fn children_follow_their_parent_and_orphans_keep_their_place() {
        // Newest first: the children were started after their parent.
        let chats = vec![chat(5), chat(4), chat(3), chat(2), chat(1)];
        let parents = HashMap::from([
            (Uuid::from_u128(5), Uuid::from_u128(2)),
            (Uuid::from_u128(4), Uuid::from_u128(2)),
            // Its parent is in another group or archived, so not in this list.
            (Uuid::from_u128(3), Uuid::from_u128(9)),
        ]);
        assert_eq!(
            order(&nest(chats, &parents)),
            [(3, false), (2, false), (5, true), (4, true), (1, false)]
        );
    }

    #[test]
    fn without_links_the_order_is_unchanged() {
        let chats = vec![chat(2), chat(1)];
        assert_eq!(
            order(&nest(chats, &HashMap::new())),
            [(2, false), (1, false)]
        );
    }

    #[test]
    fn the_caption_puts_waiting_first() {
        assert_eq!(children_caption(&[]), None);
        assert_eq!(
            children_caption(&[Activity::Working]),
            Some(("1 linked chat working".into(), false))
        );
        assert_eq!(
            children_caption(&[Activity::Thinking, Activity::Responding]),
            Some(("2 linked chats working".into(), false))
        );
        assert_eq!(
            children_caption(&[Activity::Working, Activity::Waiting]),
            Some(("1 waiting for you".into(), true))
        );
    }
}

#[cfg(test)]
mod view_tests;
