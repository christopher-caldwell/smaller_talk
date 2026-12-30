//! `extension.json`.
use super::ChatBinding;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
};

/// Panel and chat protocol versions this app speaks.
const PROTOCOL: u32 = 1;
const MAX_FILES: usize = 200;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    schema: u32,
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: Option<String>,
    protocols: BTreeMap<String, u32>,
    pub files: Vec<String>,
    #[serde(default)]
    pub settings: Vec<Setting>,
    pub panel: Option<PanelSpec>,
    pub chat: Option<ChatSpec>,
}

/// A path the user chooses at install.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Setting {
    pub name: String,
    pub label: String,
    pub kind: SettingKind,
    #[serde(default)]
    pub optional: bool,
    /// The first of these that exists is preselected.
    #[serde(default)]
    pub suggest: Vec<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SettingKind {
    File,
    Executable,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PanelSpec {
    pub id: String,
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub icon: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatSpec {
    pub id: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Pair with the package's panel, which lets the helper route to chats in the project.
    #[serde(default)]
    pub paired: bool,
}

pub(super) fn is_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// A relative path that stays inside its folder, written the one plain way.
pub(super) fn is_contained(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && !name.chars().any(char::is_control)
        && !name.contains('\\')
        && name.split('/').all(|part| !part.is_empty() && part != ".")
        && Path::new(name)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

fn one_line(text: &str, max: usize) -> bool {
    !text.trim().is_empty() && text.chars().count() <= max && !text.chars().any(char::is_control)
}

impl Manifest {
    pub(super) fn parse(bytes: &[u8]) -> Result<Self, String> {
        let manifest: Self = serde_json::from_slice(bytes)
            .map_err(|error| format!("extension.json is not valid: {error}"))?;
        manifest
            .check()
            .map_err(|why| format!("extension.json: {why}"))?;
        Ok(manifest)
    }

    fn check(&self) -> Result<(), String> {
        let require = |ok: bool, why: &str| ok.then_some(()).ok_or_else(|| why.to_owned());
        require(self.schema == 1, "this app reads schema 1")?;
        require(is_id(&self.id), "invalid id")?;
        require(one_line(&self.name, 80), "invalid name")?;
        require(one_line(&self.version, 32), "invalid version")?;
        require(
            self.description.as_ref().is_none_or(|s| one_line(s, 180)),
            "invalid description",
        )?;
        require(
            self.panel.is_some() || self.chat.is_some(),
            "it needs a panel or a chat helper",
        )?;
        let declared: BTreeSet<_> = self
            .panel
            .iter()
            .map(|_| "panel")
            .chain(self.chat.iter().map(|_| "chat"))
            .collect();
        require(
            self.protocols
                .keys()
                .map(String::as_str)
                .collect::<BTreeSet<_>>()
                == declared
                && self.protocols.values().all(|v| *v == PROTOCOL),
            "it needs a panel or chat protocol this app does not have",
        )?;
        require(
            !self.files.is_empty()
                && self.files.len() <= MAX_FILES
                && self.files.iter().all(|f| is_contained(f))
                && self
                    .files
                    .iter()
                    .map(|f| f.to_lowercase())
                    .collect::<BTreeSet<_>>()
                    .len()
                    == self.files.len()
                && !self.files.iter().any(|f| f == super::MANIFEST),
            "\"files\" must list distinct relative paths inside the package",
        )?;
        let names: BTreeSet<_> = self.settings.iter().map(|s| s.name.as_str()).collect();
        require(
            self.settings.len() <= 8
                && names.len() == self.settings.len()
                && self
                    .settings
                    .iter()
                    .all(|s| is_id(&s.name) && one_line(&s.label, 80)),
            "invalid settings",
        )?;
        if let Some(chat) = &self.chat {
            require(
                !chat.paired || self.panel.is_some(),
                "a paired chat helper needs a panel",
            )?;
        }
        // Every placeholder must be one that can be filled.
        let binding = self.chat.as_ref().map(|_| ChatBinding {
            chat: uuid::Uuid::nil(),
            chat_title: "chat".into(),
            project_name: None,
            project: Some("/project".into()),
        });
        let settings = self
            .settings
            .iter()
            .map(|s| (s.name.clone(), PathBuf::from("/setting")))
            .collect();
        let values = Values {
            package: Path::new("/package"),
            data: Path::new("/data"),
            binding: binding.as_ref(),
            settings: &settings,
        };
        for text in self.launch_text() {
            values.expand(text)?;
        }
        Ok(())
    }

    fn launch_text(&self) -> impl Iterator<Item = &str> {
        let panel = self
            .panel
            .iter()
            .flat_map(|p| std::iter::once(&p.command).chain(&p.args));
        let chat = self
            .chat
            .iter()
            .flat_map(|c| std::iter::once(&c.command).chain(&c.args));
        panel.chain(chat).map(String::as_str)
    }

    pub(super) fn uses(&self, placeholder: &str) -> bool {
        let token = format!("{{{placeholder}}}");
        self.launch_text().any(|t| t.contains(&token))
    }
}

/// What the placeholders in a launch command stand for.
pub(super) struct Values<'a> {
    pub package: &'a Path,
    pub data: &'a Path,
    pub binding: Option<&'a ChatBinding>,
    pub settings: &'a BTreeMap<String, PathBuf>,
}

impl Values<'_> {
    /// Replaces `{name}` once; substituted text is never read again.
    pub fn expand(&self, text: &str) -> Result<String, String> {
        let utf8 = |path: &Path| {
            path.to_str()
                .map(str::to_owned)
                .ok_or_else(|| "a path is not UTF-8".to_owned())
        };
        let mut out = String::new();
        let mut rest = text;
        while let Some(start) = rest.find('{') {
            let Some(length) = rest[start..].find('}') else {
                break;
            };
            out.push_str(&rest[..start]);
            let token = &rest[start + 1..start + length];
            let value = match token {
                "package" => utf8(self.package)?,
                "data" => utf8(self.data)?,
                "chat" | "chat_title" | "project" => {
                    let binding = self
                        .binding
                        .ok_or_else(|| format!("{{{token}}} needs a chat helper"))?;
                    match token {
                        "chat" => binding.chat.to_string(),
                        "chat_title" => binding.chat_title.clone(),
                        _ => utf8(
                            binding
                                .project
                                .as_deref()
                                .ok_or("{project} needs a project chat")?,
                        )?,
                    }
                }
                _ => token
                    .strip_prefix("setting:")
                    .and_then(|name| self.settings.get(name))
                    .ok_or_else(|| format!("unknown placeholder {{{token}}}"))
                    .and_then(|path| utf8(path))?,
            };
            out.push_str(&value);
            rest = &rest[start + length + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }

    pub fn expand_all(&self, texts: &[String]) -> Result<Vec<String>, String> {
        texts.iter().map(|t| self.expand(t)).collect()
    }
}
