//! Extensions installed from the composer. See `docs/extension-install.md`.
//!
//! A package is a folder with an `extension.json`. Installing copies the listed files into the
//! data folder and saves one record pointing at the copy; at startup each enabled record is
//! turned into the same panel manifest and chat extension configuration a manual setup uses.
//! Nothing from a package runs while it is staged or reviewed.
//!
//! ```text
//! extensions/records/<id>.json   one per package, including uninstalled ones
//! extensions/files/<uuid>/       the reviewed copy a record points at
//! extensions/staging/<uuid>/     a copy awaiting review
//! ```
mod manifest;
mod source;
pub use manifest::{Manifest, Setting, SettingKind};
pub use source::{ARCHIVE_ASSET, Fetch, HttpsFetch, KEY_ASSET, SIGNATURE_ASSET, fingerprint};

use crate::{ExtensionConfig, PanelManifest, discover_panels};
use manifest::{Values, is_id};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

const MAX_PANELS: usize = 32;
const MANIFEST: &str = "extension.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum PackageSource {
    Folder { path: PathBuf },
    Github { owner: String, repo: String },
}

impl std::fmt::Display for PackageSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Folder { path } => write!(f, "{}", path.display()),
            Self::Github { owner, repo } => write!(f, "https://github.com/{owner}/{repo}"),
        }
    }
}

impl PackageSource {
    /// A full folder path (`~/` allowed, spaces kept) or `https://github.com/owner/repo`.
    pub fn parse(text: &str, home: Option<&Path>) -> Result<Self, String> {
        let mut text = text.trim();
        // A path pasted with quotes around it.
        for quote in ['"', '\''] {
            if let Some(inner) = text.strip_prefix(quote).and_then(|t| t.strip_suffix(quote)) {
                text = inner;
            }
        }
        if text.contains("://") {
            const HELP: &str = "Use a public repository URL: https://github.com/owner/repo";
            let rest = text.strip_prefix("https://github.com/").ok_or(HELP)?;
            let rest = rest.strip_suffix('/').unwrap_or(rest);
            let rest = rest.strip_suffix(".git").unwrap_or(rest);
            let name = |s: &str| {
                !s.is_empty()
                    && !s.starts_with('.')
                    && s.len() <= 100
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            };
            return match rest.split_once('/') {
                Some((owner, repo)) if name(owner) && name(repo) => Ok(Self::Github {
                    // GitHub ignores case; one repository has one pinned key.
                    owner: owner.to_ascii_lowercase(),
                    repo: repo.to_ascii_lowercase(),
                }),
                _ => Err(HELP.into()),
            };
        }
        let path = match (text.strip_prefix("~/"), home) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => PathBuf::from(text),
        };
        if !path.is_absolute() {
            return Err("Give the full folder path, starting with / or ~/.".into());
        }
        Ok(Self::Folder { path })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PackageState {
    Enabled,
    Disabled,
    /// The code is gone; the approved source, key and identities are remembered.
    Uninstalled,
}

/// The project chat a chat helper is bound to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatBinding {
    pub chat: Uuid,
    pub chat_title: String,
    pub project_name: Option<String>,
    pub project: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub name: String,
    pub version: String,
    pub state: PackageState,
    pub source: PackageSource,
    /// The minisign public key pinned at first install from GitHub.
    pub key: Option<String>,
    /// Folder name under `extensions/files`.
    pub files: Option<String>,
    pub settings: BTreeMap<String, PathBuf>,
    pub binding: Option<ChatBinding>,
    pub panel: Option<String>,
    pub chat_helper: Option<String>,
    pub share_thread_history: bool,
}

/// What the user set up by hand. Read, never written.
#[derive(Default)]
pub struct Manual {
    pub panels: Vec<ManualPanel>,
    pub chat: Option<ManualChat>,
}

pub struct ManualPanel {
    pub id: String,
    pub name: Option<String>,
}

pub struct ManualChat {
    pub id: Option<String>,
    pub panel: Option<String>,
}

/// A copy of a package awaiting review. Removed when dropped, unless installed.
pub struct Staged {
    folder: PathBuf,
    pub manifest: Manifest,
    pub source: PackageSource,
    pub key: Option<String>,
}

const REFERENCE: &str = "assistant-reference.md";

fn assistant_reference(manifest: &Manifest, folder: &Path) -> Option<String> {
    if !manifest.chat.as_ref()?.paired || !manifest.files.iter().any(|name| name == REFERENCE) {
        return None;
    }
    let file = source::read_file(folder, REFERENCE).ok()?;
    if file.bytes.len() > 2048 {
        return None;
    }
    let text = String::from_utf8(file.bytes).ok()?;
    (!text.trim().is_empty()).then_some(text)
}

impl Staged {
    pub fn assistant_reference(&self) -> Option<String> {
        assistant_reference(&self.manifest, &self.folder)
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

/// What confirming a staged package would do.
#[derive(Clone, Debug)]
pub struct Review {
    /// The record being replaced, if this package was installed or uninstalled before.
    pub previous: Option<Record>,
    /// This reconnects an uninstalled package to the chat it used.
    pub reconnect: bool,
    pub binding: Option<ChatBinding>,
    /// Saved or suggested values; the rest must be chosen.
    pub settings: BTreeMap<String, PathBuf>,
    /// For an update, what differs from the installed copy.
    pub changes: Vec<String>,
}

impl Review {
    pub fn is_update(&self) -> bool {
        self.previous
            .as_ref()
            .is_some_and(|p| p.state != PackageState::Uninstalled)
    }
}

/// The managed part of what to start.
#[derive(Default)]
pub struct Launches {
    pub assistant_reference: Option<String>,
    pub panels: Vec<PanelManifest>,
    pub chat: Option<(String, ExtensionConfig)>,
    /// Package id to why it was not started.
    pub problems: BTreeMap<String, String>,
}

pub struct Packages {
    data: PathBuf,
    /// Held while this app runs, so another one does not remove copies in use.
    _lock: Option<fs::File>,
}

fn io(context: &str) -> impl Fn(std::io::Error) -> String + '_ {
    move |error| format!("{context}: {error}")
}

pub fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

impl Packages {
    /// Opens the data folder's packages and removes copies no record uses.
    pub fn open(data: &Path) -> Self {
        let root = data.join("extensions");
        let lock = fs::create_dir_all(&root)
            .and_then(|()| {
                fs::File::options()
                    .create(true)
                    .truncate(false)
                    .write(true)
                    .open(root.join(".lock"))
            })
            .ok();
        let mut packages = Self {
            data: data.into(),
            _lock: None,
        };
        if let Some(lock) = lock {
            if lock.try_lock().is_ok() {
                packages.remove_unused();
                let _ = lock.unlock();
            }
            let _ = lock.lock_shared();
            packages._lock = Some(lock);
        }
        packages
    }

    fn root(&self) -> PathBuf {
        self.data.join("extensions")
    }

    fn remove_unused(&self) {
        // Never sweep arbitrary directories in a pre-existing profile.
        self.remove_copies("staging", &BTreeSet::new());
        let (records, problems) = self.records();
        // An unreadable record may still point at a copy.
        if !problems.is_empty() {
            return;
        }
        let used: BTreeSet<_> = records.iter().filter_map(|r| r.files.as_deref()).collect();
        self.remove_copies("files", &used);
    }

    fn remove_copies(&self, group: &str, used: &BTreeSet<&str>) {
        let root = self.root();
        let folder = root.join(group);
        if root.is_symlink() || folder.is_symlink() {
            return;
        }
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !used.contains(name)
                && Uuid::parse_str(name)
                    .is_ok_and(|id| id.get_version_num() == 4 && id.to_string() == name)
                && entry.file_type().is_ok_and(|ty| ty.is_dir())
                && entry.path().join(MANIFEST).is_file()
            {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }

    /// Records ordered by id, and a line for each file that could not be read.
    pub fn records(&self) -> (Vec<Record>, Vec<String>) {
        let (mut records, mut problems) = (Vec::new(), Vec::new());
        let entries = match fs::read_dir(self.root().join("records")) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (records, problems),
            Err(e) => return (records, vec![format!("Cannot read extension records: {e}")]),
        };
        for entry in entries {
            let path = match entry {
                Ok(entry) => entry.path(),
                Err(e) => {
                    problems.push(format!("Cannot read extension record: {e}"));
                    continue;
                }
            };
            if path.extension().is_none_or(|e| e != "json") {
                continue;
            }
            let read = fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|bytes| {
                    serde_json::from_slice::<Record>(&bytes).map_err(|e| e.to_string())
                })
                .and_then(|record| {
                    let named = path.file_stem().and_then(|s| s.to_str()) == Some(&record.id);
                    let contained = record.files.as_deref().is_none_or(is_id);
                    (named && is_id(&record.id) && contained)
                        .then_some(record)
                        .ok_or_else(|| "the record does not match its file".into())
                });
            match read {
                Ok(record) => records.push(record),
                Err(why) => problems.push(format!("{}: {why}", path.display())),
            }
        }
        records.sort_by(|a, b| a.id.cmp(&b.id));
        (records, problems)
    }

    pub fn record(&self, id: &str) -> Option<Record> {
        self.records().0.into_iter().find(|r| r.id == id)
    }

    fn save(&self, record: &Record) -> Result<(), String> {
        let folder = self.root().join("records");
        fs::create_dir_all(&folder).map_err(io("Could not save the extension record"))?;
        let save = || -> std::io::Result<()> {
            let mut file = tempfile::NamedTempFile::new_in(&folder)?;
            serde_json::to_writer_pretty(&mut file, record)?;
            file.as_file().sync_all()?;
            file.persist(folder.join(format!("{}.json", record.id)))?;
            Ok(())
        };
        save().map_err(io("Could not save the extension record"))
    }

    /// The manual setup in the data folder. A file that cannot be parsed still reserves what it
    /// names.
    pub fn manual(&self) -> Manual {
        let folder = self.data.join("panels");
        let valid = discover_panels(&folder).0;
        let panels = fs::read_dir(&folder)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|e| e == "json"))
            .filter_map(|path| path.file_stem()?.to_str().map(str::to_owned))
            .map(|id| ManualPanel {
                name: valid.iter().find(|p| p.id == id).map(|p| p.name.clone()),
                id,
            })
            .collect();
        let file = self.data.join("chat-extension.json");
        let chat = fs::symlink_metadata(&file).is_ok().then(|| {
            let value: serde_json::Value = fs::read(&file)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default();
            let text = |key: &str| value.get(key).and_then(|v| v.as_str()).map(str::to_owned);
            ManualChat {
                id: text("id"),
                panel: text("panel"),
            }
        });
        Manual { panels, chat }
    }

    /// Copy a package somewhere private to be reviewed. Nothing in it is run.
    pub fn stage(&self, source: &PackageSource, fetch: &dyn Fetch) -> Result<Staged, String> {
        let source = &match source {
            PackageSource::Folder { path } => PackageSource::Folder {
                path: path
                    .canonicalize()
                    .map_err(|_| format!("{} is not a folder.", path.display()))?,
            },
            github => github.clone(),
        };
        let (files, key) = match source {
            PackageSource::Folder { path } => (source::read_folder(path)?, None),
            PackageSource::Github { owner, repo } => {
                // The key is pinned to the repository, whatever the archive says it contains.
                let pinned = self
                    .records()
                    .0
                    .into_iter()
                    .find(|r| r.source == *source)
                    .and_then(|r| r.key);
                let (files, key) = source::download(owner, repo, pinned.as_deref(), fetch)?;
                (files, Some(key))
            }
        };
        let manifest = files
            .get(MANIFEST)
            .ok_or("The package has no extension.json.")
            .map_err(str::to_owned)
            .and_then(|f| Manifest::parse(&f.bytes))?;
        let folder = self.root().join("staging").join(Uuid::new_v4().to_string());
        let staged = Staged {
            folder,
            manifest,
            source: source.clone(),
            key,
        };
        let listed = staged.manifest.files.iter().map(String::as_str);
        for name in listed.chain([MANIFEST]) {
            let file = files
                .get(name)
                .ok_or_else(|| format!("The package is missing {name}."))?;
            source::write_file(&staged.folder.join(name), file)
                .map_err(io("Could not copy the package"))?;
        }
        Ok(staged)
    }

    /// Check a staged package against everything already installed. `inbox` is the chat the
    /// command was typed in, if it can be one.
    pub fn review(
        &self,
        staged: &Staged,
        inbox: Result<ChatBinding, String>,
    ) -> Result<Review, String> {
        let manifest = &staged.manifest;
        let (records, problems) = self.records();
        if let Some(problem) = problems.first() {
            return Err(format!(
                "Fix or remove an unreadable record first: {problem}"
            ));
        }
        let previous = records.iter().find(|r| r.id == manifest.id).cloned();
        let panel = manifest.panel.as_ref().map(|p| p.id.clone());
        let chat_helper = manifest.chat.as_ref().map(|c| c.id.clone());
        if let Some(previous) = &previous {
            if previous.source != staged.source {
                return Err(format!(
                    "{} was installed from {}. A different source cannot take its place.",
                    previous.id, previous.source
                ));
            }
            if previous.panel != panel || previous.chat_helper != chat_helper {
                return Err("This version changes the panel or chat helper id.".into());
            }
        }
        self.check_collisions(
            &manifest.id,
            panel.as_deref(),
            chat_helper.as_deref(),
            &records,
        )?;
        let mut reconnect = false;
        let binding = match (&manifest.chat, &previous) {
            (None, _) => None,
            (Some(_), Some(p)) if p.state != PackageState::Uninstalled => {
                Some(p.binding.clone().ok_or("The record has no chat binding.")?)
            }
            (Some(chat), _) => {
                let binding = inbox?;
                if (chat.paired || manifest.uses("project")) && binding.project.is_none() {
                    return Err(
                        "Choose a project with a folder on this Mac, then try again in a chat there."
                            .into(),
                    );
                }
                reconnect = previous
                    .as_ref()
                    .and_then(|p| p.binding.as_ref())
                    .is_some_and(|old| old.chat == binding.chat);
                Some(binding)
            }
        };
        let saved = previous.as_ref().map(|p| &p.settings);
        let settings = manifest
            .settings
            .iter()
            .filter_map(|setting| {
                let approved = saved.and_then(|s| s.get(&setting.name)).cloned();
                let path = if let Some(path) = approved {
                    setting.check(&path).ok()?;
                    path
                } else {
                    setting
                        .suggest
                        .iter()
                        .filter_map(|path| {
                            if let Ok(relative) = path.strip_prefix("~") {
                                Some(std::env::home_dir()?.join(relative))
                            } else {
                                Some(path.clone())
                            }
                        })
                        .find(|p| p.is_absolute() && setting.check(p).is_ok())?
                };
                Some((setting.name.clone(), path))
            })
            .collect();
        let changes = previous
            .as_ref()
            .and_then(|p| Some((p, p.files.as_ref()?)))
            .map(|(p, files)| self.changes(p, &self.root().join("files").join(files), staged))
            .unwrap_or_default();
        Ok(Review {
            previous,
            reconnect,
            binding,
            settings,
            changes,
        })
    }

    fn changes(&self, previous: &Record, old: &Path, staged: &Staged) -> Vec<String> {
        let mut changes = Vec::new();
        if previous.version != staged.manifest.version {
            changes.push(format!(
                "Version {} → {}",
                previous.version, staged.manifest.version
            ));
        }
        let old_manifest = fs::read(old.join(MANIFEST))
            .ok()
            .and_then(|b| Manifest::parse(&b).ok());
        let old_files: BTreeSet<_> = old_manifest
            .iter()
            .flat_map(|m| m.files.iter().cloned())
            .chain([MANIFEST.to_owned()])
            .collect();
        let new_files: BTreeSet<_> = staged
            .manifest
            .files
            .iter()
            .cloned()
            .chain([MANIFEST.to_owned()])
            .collect();
        for name in old_files.union(&new_files) {
            let what = match (old_files.contains(name), new_files.contains(name)) {
                (false, _) => "Added",
                (_, false) => "Removed",
                _ if fs::read(old.join(name)).ok() != fs::read(staged.folder.join(name)).ok() => {
                    "Changed"
                }
                _ => continue,
            };
            changes.push(format!("{what} {name}"));
        }
        if changes.is_empty() {
            changes.push("No changes".into());
        }
        changes
    }

    fn check_collisions(
        &self,
        id: &str,
        panel: Option<&str>,
        chat_helper: Option<&str>,
        records: &[Record],
    ) -> Result<(), String> {
        let manual = self.manual();
        if let Some(panel) = panel {
            let manual_chat_panel = manual.chat.as_ref().and_then(|c| c.panel.as_deref());
            if manual.panels.iter().any(|p| p.id == panel) || manual_chat_panel == Some(panel) {
                return Err(format!(
                    "Panel id “{panel}” belongs to your manual setup. It was left alone."
                ));
            }
        }
        if chat_helper.is_some() && manual.chat.is_some() {
            return Err(
                "A manual chat-extension.json is configured, and only one chat helper can run. It was left alone."
                    .into(),
            );
        }
        for other in records.iter().filter(|r| r.id != id) {
            if other.id.eq_ignore_ascii_case(id) {
                return Err(format!("Package id conflicts with {}.", other.id));
            }
            if panel.is_some() && other.panel.as_deref() == panel {
                return Err(format!("{} already uses this panel id.", other.id));
            }
            if chat_helper.is_some()
                && (other.chat_helper.as_deref() == chat_helper
                    || other.state != PackageState::Uninstalled && other.chat_helper.is_some())
            {
                return Err(format!(
                    "{} already uses the chat helper. Uninstall it first.",
                    other.id
                ));
            }
        }
        let panels = manual.panels.len()
            + records
                .iter()
                .filter(|r| r.id != id && r.state != PackageState::Uninstalled && r.panel.is_some())
                .count();
        if panel.is_some() && panels >= MAX_PANELS {
            return Err(format!("There are already {MAX_PANELS} panels."));
        }
        Ok(())
    }

    /// Keep the reviewed copy and point the record at it. The previous copy stays until the
    /// next start, because this run may still be using it.
    pub fn install(
        &self,
        staged: &Staged,
        review: &Review,
        settings: BTreeMap<String, PathBuf>,
        share_thread_history: bool,
    ) -> Result<Record, String> {
        let manifest = &staged.manifest;
        // Something may have changed while the review was open.
        let (records, problems) = self.records();
        if let Some(problem) = problems.first() {
            return Err(problem.clone());
        }
        if records.iter().find(|r| r.id == manifest.id) != review.previous.as_ref() {
            return Err("The installed extension changed. Run the command again.".into());
        }
        self.check_collisions(
            &manifest.id,
            manifest.panel.as_ref().map(|p| p.id.as_str()),
            manifest.chat.as_ref().map(|c| c.id.as_str()),
            &records,
        )?;
        let files = Uuid::new_v4().to_string();
        let record = Record {
            id: manifest.id.clone(),
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            state: match &review.previous {
                Some(p) if p.state == PackageState::Disabled => PackageState::Disabled,
                _ => PackageState::Enabled,
            },
            source: staged.source.clone(),
            key: staged.key.clone(),
            files: Some(files.clone()),
            settings,
            binding: review.binding.clone(),
            panel: manifest.panel.as_ref().map(|p| p.id.clone()),
            chat_helper: manifest.chat.as_ref().map(|c| c.id.clone()),
            share_thread_history: share_thread_history
                && manifest.chat.as_ref().is_some_and(|c| c.paired),
        };
        let destination = self.root().join("files").join(files);
        // Prove the launch configuration is usable before anything changes.
        launch(manifest, &record, &staged.folder, &self.root())?;
        fs::create_dir_all(self.root().join("files"))
            .map_err(io("Could not install the package"))?;
        fs::rename(&staged.folder, &destination).map_err(io("Could not install the package"))?;
        if let Err(error) = self.save(&record) {
            let _ = fs::remove_dir_all(&destination);
            return Err(error);
        }
        Ok(record)
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<(), String> {
        let (records, _) = self.records();
        let mut record = records
            .iter()
            .find(|r| r.id == id && r.state != PackageState::Uninstalled)
            .cloned()
            .ok_or_else(|| format!("{id} is not installed."))?;
        if enabled {
            self.check_collisions(
                id,
                record.panel.as_deref(),
                record.chat_helper.as_deref(),
                &records,
            )?;
        }
        record.state = if enabled {
            PackageState::Enabled
        } else {
            PackageState::Disabled
        };
        self.save(&record)
    }

    /// Forget the code. Chats, settings, the source and any tool data are not touched.
    pub fn uninstall(&self, id: &str) -> Result<(), String> {
        let mut record = self
            .record(id)
            .filter(|r| r.state != PackageState::Uninstalled)
            .ok_or_else(|| format!("{id} is not installed."))?;
        record.state = PackageState::Uninstalled;
        record.files = None;
        self.save(&record)
    }

    /// What to start for the enabled records.
    pub fn launches(&self) -> Launches {
        let mut launches = Launches::default();
        let (records, _) = self.records();
        let manual = self.manual();
        for record in records.iter().filter(|r| r.state == PackageState::Enabled) {
            let mut start = || -> Result<_, String> {
                let files = record.files.as_ref().ok_or("its files are missing")?;
                let folder = self.root().join("files").join(files);
                let manifest = fs::read(folder.join(MANIFEST))
                    .map_err(|_| "its files are missing".to_owned())
                    .and_then(|b| Manifest::parse(&b))?;
                self.check_collisions(
                    &record.id,
                    record.panel.as_deref(),
                    record.chat_helper.as_deref(),
                    &records,
                )?;
                if let Some(project) = record.binding.as_ref().and_then(|b| b.project.as_ref())
                    && !project.is_dir()
                {
                    return Err(format!("{} is not a folder", project.display()));
                }
                let pair = launch(&manifest, record, &folder, &self.root())?;
                if let Some(text) = assistant_reference(&manifest, &folder) {
                    launches.assistant_reference = Some(
                        serde_json::json!({
                            "extension": manifest.name, "version": manifest.version,
                            "installation_folder": folder, "reference": text
                        })
                        .to_string()
                        .replace('<', r"\u003c")
                        .replace('$', r"\u0024"),
                    );
                }
                Ok(pair)
            };
            match start() {
                Ok((panel, chat)) => {
                    if manual.panels.len() + launches.panels.len() < MAX_PANELS {
                        launches.panels.extend(panel);
                    }
                    if let Some(chat) = chat {
                        launches.chat = Some((record.id.clone(), chat));
                    }
                }
                Err(why) => {
                    launches.problems.insert(record.id.clone(), why);
                }
            }
        }
        launches
    }
}

impl Setting {
    pub fn check(&self, path: &Path) -> Result<(), String> {
        let usable = match self.kind {
            SettingKind::File => path.is_file(),
            SettingKind::Executable => is_executable(path),
        };
        usable.then_some(()).ok_or_else(|| {
            format!(
                "{}: {} is not a usable {}",
                self.label,
                path.display(),
                match self.kind {
                    SettingKind::File => "file",
                    SettingKind::Executable => "program",
                }
            )
        })
    }
}

/// The record's launch configuration, built through the parsers a manual setup uses.
fn launch(
    manifest: &Manifest,
    record: &Record,
    folder: &Path,
    root: &Path,
) -> Result<(Option<PanelManifest>, Option<ExtensionConfig>), String> {
    if manifest.id != record.id
        || manifest.panel.as_ref().map(|s| &s.id) != record.panel.as_ref()
        || manifest.chat.as_ref().map(|s| &s.id) != record.chat_helper.as_ref()
    {
        return Err("The package no longer matches its registration.".into());
    }
    // Keep an omitted optional path distinct from a saved file that disappeared.
    let mut settings = record.settings.clone();
    for setting in &manifest.settings {
        match settings.get(&setting.name) {
            Some(path) => setting.check(path)?,
            None if setting.optional => {
                settings.insert(setting.name.clone(), PathBuf::new());
            }
            None => return Err(format!("Choose {}.", setting.label)),
        }
    }
    let values = Values {
        package: folder,
        data: &root.join("data").join(&record.id),
        binding: record.binding.as_ref(),
        settings: &settings,
    };
    let panel = manifest
        .panel
        .as_ref()
        .map(|spec| {
            let value = serde_json::json!({
                "id": spec.id,
                "name": spec.name,
                "command": values.expand(&spec.command)?,
                "args": values.expand_all(&spec.args)?,
            });
            PanelManifest::parse(&value.to_string())
        })
        .transpose()?;
    let chat = manifest
        .chat
        .as_ref()
        .map(|spec| {
            let binding = record.binding.as_ref().ok_or("it has no chat binding")?;
            let mut value = serde_json::json!({
                "id": spec.id,
                "chat": binding.chat.to_string(),
                "command": values.expand(&spec.command)?,
                "args": values.expand_all(&spec.args)?,
            });
            if spec.paired
                && let Some(panel) = &manifest.panel
            {
                value["panel"] = panel.id.clone().into();
                value["share_thread_history"] = record.share_thread_history.into();
            }
            ExtensionConfig::parse(&value.to_string())
        })
        .transpose()?;
    for command in panel
        .iter()
        .map(|p| &p.command)
        .chain(chat.iter().map(|c| &c.command))
    {
        if !is_executable(command) {
            return Err(format!("{} is not an executable file", command.display()));
        }
    }
    Ok((panel, chat))
}

impl Review {
    /// The commands as they would run, with unchosen settings named.
    pub fn programs(
        &self,
        manifest: &Manifest,
        settings: &BTreeMap<String, PathBuf>,
    ) -> [String; 2] {
        let show = |command: &str, args: &[String]| {
            let mut line = std::iter::once(command)
                .chain(args.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join(" ");
            let binding = self.binding.as_ref();
            line = line
                .replace("{package}", "‹installed copy›")
                .replace("{data}", "‹extension data›");
            for setting in &manifest.settings {
                let value = settings.get(&setting.name).map_or_else(
                    || {
                        if setting.optional {
                            String::new()
                        } else {
                            format!("‹choose {}›", setting.label)
                        }
                    },
                    |p| p.display().to_string(),
                );
                line = line.replace(&format!("{{setting:{}}}", setting.name), &value);
            }
            if let Some(binding) = binding {
                line = line
                    .replace("{chat}", &binding.chat.to_string())
                    .replace("{chat_title}", &binding.chat_title);
                if let Some(project) = &binding.project {
                    line = line.replace("{project}", &project.display().to_string());
                }
            }
            line
        };
        [
            manifest
                .panel
                .as_ref()
                .map(|p| show(&p.command, &p.args))
                .unwrap_or_default(),
            manifest
                .chat
                .as_ref()
                .map(|c| show(&c.command, &c.args))
                .unwrap_or_default(),
        ]
    }
}

#[cfg(test)]
mod tests;
