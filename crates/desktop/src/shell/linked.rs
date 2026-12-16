//! How linked chats are shown: children under their parent in the sidebar, the parent's
//! summary of what its children are doing, and the "Started by" line in a child.
use super::*;

/// Keep sidebar order, moving children below parents in the same visible group.
/// Indices refer to the shell's chat list for this render only.
pub(super) fn nest(
    group: Vec<usize>,
    chats: &[Chat],
    parents: &HashMap<Uuid, Uuid>,
) -> Vec<(usize, bool)> {
    if parents.is_empty() {
        return group.into_iter().map(|i| (i, false)).collect();
    }
    let present: HashSet<_> = group.iter().map(|&i| chats[i].id).collect();
    let mut children = HashMap::<Uuid, Vec<usize>>::new();
    let mut listed = Vec::with_capacity(group.len());
    let mut top = Vec::new();
    for i in group {
        let id = chats[i].id;
        if let Some(&parent) = parents.get(&id)
            && parent != id
            && present.contains(&parent)
        {
            children.entry(parent).or_default().push(i);
        } else {
            top.push(i);
        }
    }
    for i in top {
        let id = chats[i].id;
        listed.push((i, false));
        if let Some(group) = children.remove(&id) {
            listed.extend(group.into_iter().map(|child| (child, true)));
        }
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

    #[test]
    fn children_follow_their_parent_and_orphans_keep_their_place() {
        // Newest first: the children were started after their parent.
        let chats = [5, 9, 4, 3, 2, 1].map(chat);
        let parents = HashMap::from([
            (Uuid::from_u128(5), Uuid::from_u128(2)),
            (Uuid::from_u128(4), Uuid::from_u128(2)),
            // Its parent is in another group or archived, so not in this list.
            (Uuid::from_u128(3), Uuid::from_u128(9)),
        ]);
        assert_eq!(
            nest(vec![0, 2, 3, 4, 5], &chats, &parents),
            [(3, false), (4, false), (0, true), (2, true), (5, false)]
        );
    }

    #[test]
    fn without_links_the_order_is_unchanged() {
        let chats = vec![chat(2), chat(1)];
        assert_eq!(
            nest(vec![0, 1], &chats, &HashMap::new()),
            [(0, false), (1, false)]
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
