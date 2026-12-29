//! Presentation for Model View v1 snapshots. Never change the stored transcript.
use super::*;
use sha2::{Digest, Sha256};
use smaller_talk_infrastructure::PanelManifest;
use sqlx::ConnectOptions;
use std::{io::Write, path::Path};

const HEADER: &str = "Text from Model View (local panel):";
const LINK: &str = ". Read the local model context at \"";
const END: &str = ".json\" and follow its guide.";

pub(super) struct Note<'a> {
    heading: &'a str,
    directory: &'a str,
    key: &'a str,
    pub comment: &'a str,
}

pub(super) fn parse(text: &str) -> Option<Note<'_>> {
    let (line, comment) = text.split_once("\nComment: ").unwrap_or((text, ""));
    let (heading, location) = line.strip_suffix(END)?.rsplit_once(LINK)?;
    let (directory, key) = location.rsplit_once("/Selections/")?;
    // Presentation only. A quoted path never authorizes a filesystem lookup.
    if directory.is_empty()
        || directory.contains(['\n', '"'])
        || Path::new(directory)
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return None;
    }
    if key.len() != 24 || !key.bytes().all(|c| c.is_ascii_hexdigit()) || heading.contains('\n') {
        return None;
    }
    Some(Note {
        heading,
        directory,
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
    async fn revised(
        &self,
        manifest: &PanelManifest,
        project: &Path,
        chat: Uuid,
        comment: &str,
    ) -> anyhow::Result<String> {
        let [_, flag, store] = manifest.args.as_slice() else {
            anyhow::bail!("Unknown registration")
        };
        anyhow::ensure!(
            manifest.id == "model-view"
                && manifest.name == "Model View"
                && manifest.include_chat_id
                && flag == "--store"
                && Path::new(store).is_absolute(),
            "Expected a chat-bound registration"
        );
        let root = Path::new(store).canonicalize()?;
        let project = project.canonicalize()?;
        let expected = root.strip_prefix(&project).unwrap_or(&root);
        anyhow::ensure!(expected.to_str() == Some(self.directory), "Wrong store");
        anyhow::ensure!(
            comment.chars().count() <= 1200
                && comment
                    .chars()
                    .all(|c| !c.is_control() || c == '\n' || c == '\t'),
            "Use up to 1,200 characters."
        );
        let dir = root.join("Selections");
        let path = dir.join(format!("{}.json", self.key));
        let db = root.join("models.sqlite3");
        anyhow::ensure!(
            path.canonicalize()? == path
                && db.canonicalize()? == db
                && path.is_file()
                && path.metadata()?.len() <= 262144,
            "Invalid selection file"
        );
        let raw = std::fs::read(path)?;
        anyhow::ensure!(snapshot_key(&raw) == self.key, "Selection changed");
        let mut packet: serde_json::Value = serde_json::from_slice(&raw)?;
        let edit = packet["edit"]
            .as_i64()
            .ok_or_else(|| anyhow::anyhow!("Missing edit"))?;
        anyhow::ensure!(
            packet["picks"].as_array().is_some_and(|p| !p.is_empty())
                && packet["version"] == edit
                && packet["comment"].as_str().unwrap_or("") == self.comment,
            "Selection changed"
        );
        // Opening a draft must never create a binding or advance model history.
        let mut conn = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(db)
            .read_only(true)
            .busy_timeout(std::time::Duration::from_millis(75))
            .connect()
            .await?;
        let (model, mesh): (String,String) = sqlx::query_as(
            "SELECT b.model, v.mesh FROM bindings b JOIN versions v ON v.model=b.model WHERE b.chat=? AND v.v=?"
        ).bind(chat.to_string()).bind(edit).fetch_one(&mut conn).await?;
        anyhow::ensure!(
            packet["model"] == model && packet["mesh"] == mesh,
            "Wrong model or stale mesh"
        );
        packet["comment"] = comment.into();
        let bytes = serde_json::to_vec(&packet)?;
        anyhow::ensure!(bytes.len() <= 262144, "Selection too large");
        let key = snapshot_key(&bytes);
        let text = format!(
            "{}{LINK}{}/Selections/{key}{END}\nComment: {comment}",
            self.heading, self.directory
        );
        anyhow::ensure!(text.len() <= 8192, "Note too long");
        let dest = dir.join(format!("{key}.json"));
        match std::fs::File::create_new(&dest) {
            Ok(mut file) => file.write_all(&bytes)?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                anyhow::ensure!(
                    dest.canonicalize()? == dest
                        && dest.is_file()
                        && dest.metadata()?.len() == bytes.len() as u64
                        && std::fs::read(dest)? == bytes,
                    "Snapshot conflict"
                );
            }
            Err(e) => return Err(e.into()),
        }
        Ok(text)
    }
}

fn snapshot_key(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))[..24].to_owned()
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
                let registration = self.panel.installed().iter().find(|m| m.id == "model-view");
                let result = match (root, registration) {
                    _ if comment.is_empty() => {
                        Err(anyhow::anyhow!("Enter a note or remove the annotation."))
                    }
                    (Some(dir), Some(manifest)) => self
                        .services
                        .runtime
                        .block_on(n.revised(manifest, dir, id, comment)),
                    _ => Err(anyhow::anyhow!("Missing panel or project")),
                };
                match result {
                    Ok(text) => {
                        item.text = text;
                        item.title = note(item).unwrap().label().chars().take(155).collect();
                        self.draft_changed(id, cx);
                    }
                    Err(e) => {
                        edit.error = Some(
                            if comment.is_empty() || comment.chars().count() > 1200 {
                                e.to_string()
                            } else {
                                "Couldn’t save this note. Reopen Model View and select the surface again.".into()
                            },
                        );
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
            "Bearing mount · v2 · bushing · face-5{LINK}History/Selections/abcdef0123456789abcdef01{END}\nComment: Make this 16 mm.\n\nKeep the outside."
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

    #[tokio::test]
    async fn registered_model_note_revision_is_bound_to_chat_and_mesh() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let project = root.join("project");
        let store = root.join("App Data/ModelView/ChatHistory");
        let dir = store.join("Selections");
        std::fs::create_dir(&project)?;
        std::fs::create_dir_all(&dir)?;
        let manifest = PanelManifest::parse(
            &serde_json::json!({
                "id":"model-view","name":"Model View","command":"/usr/bin/python3",
                "include_chat_id":true,"args":["/app/panel.py","--store",store]
            })
            .to_string(),
        )
        .unwrap();
        let chat = Uuid::new_v4();
        let mut db = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(store.join("models.sqlite3"))
            .create_if_missing(true)
            .connect()
            .await?;
        sqlx::raw_sql(
            "CREATE TABLE bindings(chat TEXT,model TEXT);
            CREATE TABLE versions(model TEXT,v INTEGER,mesh TEXT);
            INSERT INTO versions VALUES ('mount',7,'original');",
        )
        .execute(&mut db)
        .await?;
        sqlx::query("INSERT INTO bindings VALUES (?, 'mount'), (?, 'other')")
            .bind(chat.to_string())
            .bind(Uuid::nil().to_string())
            .execute(&mut db)
            .await?;
        for (heading, release) in [
            ("bushing Rim top face · Draft", None),
            ("Mount · v2 · bushing · Rim top face", Some(2)),
        ] {
            let mut packet = serde_json::json!({"model":"mount","edit":7,"version":7,"publishedVersion":release,"mesh":"original",
                "picks":[{"ref":"mount/7/bushing/face-5","localMm":[6.40673,-11.87764,20]}],"guide":"guide","tool":"command","comment":"First"});
            let raw = serde_json::to_vec(&packet)?;
            let key = snapshot_key(&raw);
            let path = dir.join(format!("{key}.json"));
            let text = format!(
                "{heading}{LINK}{}{END}\nComment: First",
                path.with_extension("").display()
            );
            let n = parse(&text).unwrap();
            assert!(
                n.revised(&manifest, &project, chat, "Missing")
                    .await
                    .is_err()
            );
            std::fs::write(&path, &raw)?;
            assert!(
                n.revised(&manifest, &project, Uuid::nil(), "Wrong chat")
                    .await
                    .is_err()
            );
            let wrong = text.replace("ChatHistory", "other");
            assert!(
                parse(&wrong)
                    .unwrap()
                    .revised(&manifest, &project, chat, "Wrong store")
                    .await
                    .is_err()
            );
            let stale = text.replace("First", "Old");
            assert!(
                parse(&stale)
                    .unwrap()
                    .revised(&manifest, &project, chat, "Stale")
                    .await
                    .is_err()
            );
            sqlx::query("UPDATE versions SET mesh='changed'")
                .execute(&mut db)
                .await?;
            assert!(
                n.revised(&manifest, &project, chat, "Stale mesh")
                    .await
                    .is_err()
            );
            sqlx::query("UPDATE versions SET mesh='original'")
                .execute(&mut db)
                .await?;
            let comment = "Keep rim\n\nCheck $5 clearance";
            let edited = n.revised(&manifest, &project, chat, comment).await?;
            let revised = parse(&edited).unwrap();
            assert_ne!(n.key, revised.key);
            assert_eq!(std::fs::read(&path)?, raw);
            packet["comment"] = comment.into();
            let saved = std::fs::read(dir.join(format!("{}.json", revised.key)))?;
            assert_eq!(serde_json::from_slice::<serde_json::Value>(&saved)?, packet);
            assert!(
                revised
                    .revised(&manifest, &project, chat, "Second edit")
                    .await
                    .is_ok()
            );
            let quote = super::super::extension::quoted_text(
                "Text from",
                "Model View",
                "local panel",
                &edited,
            );
            assert_eq!(references(&quote)[0].0, revised.key);
            let shown = display(&quote);
            assert!(
                shown.contains("Check $5 clearance")
                    && !shown.contains("Selections")
                    && !shown.contains("guide")
            );
            std::fs::write(path, b"{}")?;
            assert!(
                n.revised(&manifest, &project, chat, "Tampered")
                    .await
                    .is_err()
            );
        }
        Ok(())
    }
}
