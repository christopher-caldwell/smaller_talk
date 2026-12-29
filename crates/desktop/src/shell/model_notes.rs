//! Presentation for Model View v1 snapshots. Never change the stored transcript.
use super::*;
use std::io::Write;

const HEADER: &str = "Text from Model View (local panel):";
const LINK: &str = ". Read the local model context at \"History/Selections/";
const END: &str = ".json\" and follow its guide.";

pub(super) struct Note<'a> {
    heading: &'a str,
    key: &'a str,
    pub comment: &'a str,
}

pub(super) fn parse(text: &str) -> Option<Note<'_>> {
    let (line, comment) = text.split_once("\nComment: ").unwrap_or((text, ""));
    let (heading, key) = line.strip_suffix(END)?.rsplit_once(LINK)?;
    if key.len() != 24 || !key.bytes().all(|c| c.is_ascii_hexdigit()) || heading.contains('\n') {
        return None;
    }
    Some(Note {
        heading,
        key,
        comment,
    })
}

pub(super) fn note(item: &PanelContext) -> Option<Note<'_>> {
    if item.source != "Model View" {
        return None;
    }
    parse(&item.text)
}

fn name(raw: &str) -> String {
    let raw = raw.replace(['_', '.', '-'], " ");
    let mut chars = raw.chars();
    match chars.next() {
        Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}
impl Note<'_> {
    pub fn marker(&self) -> Option<&str> {
        let h = self.heading;
        (h != "New model" && h != "Model context · Draft" && !h.ends_with(" · Model context"))
            .then_some(self.key)
    }

    pub fn target(&self) -> String {
        let parts = self.heading.split(" · ").collect::<Vec<_>>();
        let Some(v) = parts.iter().rposition(|s| {
            s.strip_prefix('v')
                .is_some_and(|n| n.parse::<u64>().is_ok())
        }) else {
            return self
                .heading
                .strip_suffix(" · Draft")
                .map(name)
                .unwrap_or_else(|| self.heading.into());
        };
        let part = parts.get(v + 1).copied().unwrap_or("Model");
        let label = if part == "Model context" {
            parts[..v].join(" · ")
        } else if let Some(face) = parts.get(v + 2) {
            if face.starts_with("face-") {
                format!("{} surface", name(part))
            } else {
                format!("{} {}", name(part), name(face).to_lowercase())
            }
        } else {
            name(part)
        };
        format!("{label} · {}", parts[v])
    }
    pub fn label(&self) -> String {
        let short = self
            .comment
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if short.is_empty() {
            self.target()
        } else {
            format!(
                "{} · {}",
                self.target(),
                short.chars().take(85).collect::<String>()
            )
        }
    }
    fn revised(&self, root: &std::path::Path, comment: &str) -> anyhow::Result<String> {
        anyhow::ensure!(
            comment.chars().count() <= 1200
                && comment
                    .chars()
                    .all(|c| !c.is_control() || c == '\n' || c == '\t'),
            "Use up to 1,200 characters."
        );
        let dir = root.join("History/Selections");
        let path = dir.join(format!("{}.json", self.key));
        anyhow::ensure!(
            path.canonicalize()?
                == root
                    .canonicalize()?
                    .join("History/Selections")
                    .join(format!("{}.json", self.key))
                && path.metadata()?.len() < 131072,
            "Invalid selection file"
        );
        let mut packet: serde_json::Value = serde_json::from_slice(&std::fs::read(path)?)?;
        anyhow::ensure!(
            packet["picks"].is_array()
                && packet["model"].is_string()
                && packet["comment"].as_str().unwrap_or("") == self.comment,
            "Selection changed"
        );
        packet["comment"] = comment.into();
        let key = Uuid::new_v4().simple().to_string();
        let key = &key[..24];
        let text = format!("{}{LINK}{key}{END}\nComment: {comment}", self.heading);
        anyhow::ensure!(text.len() <= 8192, "Note too long");
        let mut file = std::fs::File::create_new(dir.join(format!("{key}.json")))?;
        file.write_all(&serde_json::to_vec(&packet)?)?;
        Ok(text)
    }
}

fn quote_body(block: &str) -> Option<String> {
    let lines = block.strip_prefix(HEADER)?.strip_prefix('\n')?;
    Some(
        lines
            .lines()
            .map(|s| {
                if s == ">" {
                    Some("")
                } else {
                    s.strip_prefix("> ")
                }
            })
            .collect::<Option<Vec<_>>>()?
            .join("\n"),
    )
}

pub(crate) fn references(text: &str) -> Vec<(String, String)> {
    if !text.contains(HEADER) {
        return Vec::new();
    }
    text.split("\n\n")
        .filter_map(quote_body)
        .filter_map(|body| {
            let n = parse(&body)?;
            Some((n.marker()?.to_string(), n.target().replace("\\$", "$")))
        })
        .collect()
}

// Recognize complete panel quotes only. Ordinary prose and other panels pass through.
pub(super) fn display(text: &str) -> String {
    if !text.contains(HEADER) {
        return text.into();
    }
    let mut number = 0;
    text.split("\n\n")
        .map(|block| {
            let Some(body) = quote_body(block) else {
                return block.to_owned();
            };
            let Some(n) = parse(&body) else {
                return block.to_owned();
            };
            let escape = |s: &str| {
                s.chars()
                    .flat_map(|c| {
                        if "\\*_~`[]<>#|!".contains(c) {
                            vec!['\\', c]
                        } else {
                            vec![c]
                        }
                    })
                    .collect::<String>()
            };
            let mut title = escape(&n.target().replace("\\$", "$"));
            if n.marker().is_some() {
                number += 1;
                title = format!("{number} · {title}");
            }
            if n.comment.is_empty() {
                return format!("**{title}**");
            }
            let comment = escape(&n.comment.replace("\\$", "$")).replace('\n', "  \n");
            format!("**{title}**  \n{comment}")
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub(super) struct Editing {
    pub chat: Uuid,
    pub key: String,
    pub editor: Entity<Composer>,
    pub error: Option<String>,
}
impl ChatsView {
    pub(super) fn edit_model_note(
        &mut self,
        chat: Uuid,
        key: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.panel.edit.is_some() {
            return;
        }
        let Some(n) = self
            .states
            .get(&chat)
            .and_then(|s| s.panel_context.iter().find(|i| i.id == key))
            .and_then(note)
        else {
            return;
        };
        let editor = cx.new(Composer::new);
        editor.update(cx, |e, cx| {
            e.set_placeholder("Edit annotation…");
            e.set_font_size(14.);
            e.set_max_rows(6, cx);
            e.set_content(n.comment.into(), window, cx);
        });
        cx.subscribe(&editor, |this, _, _: &composer::Submitted, cx| {
            this.finish_model_note(true, cx)
        })
        .detach();
        cx.subscribe(&editor, |this, _, _: &composer::Canceled, cx| {
            this.finish_model_note(false, cx)
        })
        .detach();
        self.focus_composer = false;
        editor.focus_handle(cx).focus(window, cx);
        self.panel.expanded = Some(key.clone());
        self.panel.edit = Some(Editing {
            chat,
            key,
            editor,
            error: None,
        });
        cx.notify();
    }
    pub(super) fn finish_model_note(&mut self, save: bool, cx: &mut Context<Self>) {
        let Some(mut edit) = self.panel.edit.take() else {
            return;
        };
        let id = edit.chat;
        if save
            && let Some(state) = self.states.get_mut(&id)
            && let Some(item) = state.panel_context.iter_mut().find(|i| i.id == edit.key)
            && let Some(n) = note(item)
        {
            let content = edit.editor.read(cx).content();
            let comment = content.trim();
            if comment != n.comment {
                let root = self
                    .projects
                    .iter()
                    .find(|p| {
                        state.preferences.project_id.as_deref() == Some(p.id.to_string().as_str())
                    })
                    .and_then(|p| p.folder.as_deref());
                let result = match root {
                    _ if comment.is_empty() => {
                        Err(anyhow::anyhow!("Enter a note or remove the annotation."))
                    }
                    Some(dir) => n.revised(dir, comment),
                    None => Err(anyhow::anyhow!("No project folder")),
                };
                match result {
                    Ok(text) => {
                        item.text = text;
                        item.title = note(item).unwrap().label().chars().take(155).collect();
                        self.draft_changed(id, cx);
                    }
                    Err(e) => {
                        edit.error =
                            Some(if comment.is_empty() || comment.chars().count() > 1200 {
                                e.to_string()
                            } else {
                                "Couldn’t save this note. Check the model’s project folder.".into()
                            });
                        self.panel.edit = Some(edit);
                        cx.notify();
                        return;
                    }
                }
            }
        }
        self.panel.expanded = None;
        self.focus_composer = true;
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn model_note_transcript_keeps_human_text() {
        let raw = format!(
            "Bearing mount · v2 · bushing · face-5{LINK}abcdef0123456789abcdef01{END}\nComment: Make this 16 mm.\n\nKeep the outside."
        );
        let quote =
            super::super::extension::quoted_text("Text from", "Model View", "local panel", &raw);
        let text = format!(
            "Overall request\n\n{quote}{}",
            quote.replace("face-5", "bore")
        );
        let shown = display(text.trim_end());
        assert_eq!(
            shown,
            "Overall request\n\n**1 · Bushing surface · v2**  \nMake this 16 mm.  \n  \nKeep the outside.\n\n**2 · Bushing bore · v2**  \nMake this 16 mm.  \n  \nKeep the outside."
        );
        assert_eq!(display(&raw), raw);
        let unrelated = text.replace("Model View", "Other");
        assert_eq!(display(&unrelated), unrelated);
        assert!(parse(&raw.replace("abcdef0123456789abcdef01", "../../private")).is_none());
    }
}
