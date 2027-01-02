//! A provider link belongs to this installation only while it points at its exact package copy.
use super::*;
use std::os::unix::fs::symlink;

impl Manifest {
    fn skill_folder(&self) -> PathBuf {
        Path::new("skills").join(&self.id)
    }

    pub(super) fn has_skill(&self) -> bool {
        let file = self.skill_folder().join("SKILL.md");
        self.files.iter().any(|name| Path::new(name) == file)
    }
}

impl Staged {
    pub fn skill_description(&self) -> Option<String> {
        if !self.manifest.has_skill() {
            return None;
        }
        let text = fs::read_to_string(
            self.folder
                .join(self.manifest.skill_folder())
                .join("SKILL.md"),
        )
        .ok()?;
        let meta = crate::skills::frontmatter(&text)?;
        let description = meta["description"].as_str()?.trim();
        (meta["name"].as_str()? == self.manifest.id && !description.is_empty())
            .then(|| description.to_owned())
    }
}

impl Packages {
    pub fn with_skill_locations(mut self, locations: crate::SkillLocations) -> Self {
        self.skill_locations = locations;
        self
    }

    fn link_path(&self, provider: Provider, id: &str) -> Option<PathBuf> {
        let locations = &self.skill_locations;
        let root = match provider {
            Provider::Codex => locations.home.as_ref()?.join(".agents"),
            Provider::Claude => locations
                .claude_config
                .clone()
                .or_else(|| Some(locations.home.as_ref()?.join(".claude")))?,
            Provider::OpenCode => crate::opencode::config_dir(locations.home.as_ref()?),
            Provider::Gemini => locations.home.as_ref()?.join(".gemini/config"),
        };
        root.is_absolute().then(|| root.join("skills").join(id))
    }

    fn target(&self, record: &Record) -> Option<PathBuf> {
        if record.state != PackageState::Enabled {
            return None;
        }
        Some(
            self.root()
                .join("files")
                .join(record.files.as_ref()?)
                .join("skills")
                .join(&record.id),
        )
    }

    fn owned_target(&self, record: &Record, provider: Provider, path: &Path) -> Option<PathBuf> {
        if record.skills.as_ref()?.get(&provider)? != path {
            return None;
        }
        let target = self.target(record)?;
        (fs::read_link(path).ok()? == target).then_some(target)
    }

    pub(super) fn skill_choices(
        &self,
        manifest: &Manifest,
        previous: Option<&Record>,
    ) -> BTreeMap<Provider, Option<bool>> {
        if !manifest.has_skill() {
            return BTreeMap::new();
        }
        smaller_talk_domain::PROVIDERS
            .into_iter()
            .map(|provider| {
                let available = self.link_path(provider, &manifest.id).and_then(|path| {
                    match fs::symlink_metadata(&path) {
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Ok(_)
                            if previous
                                .and_then(|r| self.owned_target(r, provider, &path))
                                .is_some() => {}
                        _ => return None,
                    }
                    Some(
                        previous
                            .and_then(|r| r.skills.as_ref())
                            .is_some_and(|s| s.contains_key(&provider)),
                    )
                });
                (provider, available)
            })
            .collect()
    }

    pub(super) fn selected_skills(
        &self,
        manifest: &Manifest,
        review: &Review,
    ) -> Option<BTreeMap<Provider, PathBuf>> {
        manifest.has_skill().then(|| {
            review
                .skills
                .iter()
                .filter_map(|(&p, selected)| {
                    if *selected != Some(true) {
                        return None;
                    }
                    Some((p, self.link_path(p, &manifest.id)?))
                })
                .collect()
        })
    }

    pub(super) fn save_with_skills(
        &self,
        old: Option<&Record>,
        new: &Record,
    ) -> Result<(), String> {
        let mut removed = Vec::new();
        let mut added = Vec::new();
        let mut apply = || -> Result<(), String> {
            if let Some(previous) = old {
                for (&provider, path) in previous.skills.iter().flatten() {
                    if let Some(target) = self.owned_target(previous, provider, path) {
                        fs::remove_file(path)
                            .map_err(io("Could not disconnect the assistant skill"))?;
                        removed.push((path, target));
                    }
                }
            }
            if let Some(target) = self.target(new) {
                for (&provider, path) in new.skills.iter().flatten() {
                    if self.link_path(provider, &new.id).as_ref() != Some(path) {
                        return Err(
                            "The skills folder changed. Update the extension to reconnect it."
                                .into(),
                        );
                    }
                    if !target.join("SKILL.md").is_file() {
                        return Err(
                            "The skill is missing. Update the extension to restore it.".into()
                        );
                    }
                    fs::create_dir_all(path.parent().ok_or("Missing skills folder")?)
                        .map_err(io("Could not create the skills folder"))?;
                    // symlink() never replaces another file, including a dangling link.
                    symlink(&target, path).map_err(|e| {
                        format!("Could not install the {} skill. {e}", provider.label())
                    })?;
                    added.push((path, target.clone()));
                }
            }
            self.save(new)
        };
        let result = apply();
        if result.is_err() {
            for (path, target) in added {
                if fs::read_link(path).ok() == Some(target) {
                    let _ = fs::remove_file(path);
                }
            }
            for (path, target) in removed {
                let _ = symlink(target, path);
            }
        }
        result
    }
}
