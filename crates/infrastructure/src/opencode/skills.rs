//! OpenCode's documented skill folders. A skill's id comes from its path, and a source read
//! later replaces an earlier one with the same id. Folders named in `skills` settings are not
//! read.
use crate::{SkillLocations, skills::frontmatter};
use smaller_talk_application::ExecutionError;
use smaller_talk_domain::*;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// Commands of the CLI's own, which take the name before a skill can.
const COMMANDS: [&str; 5] = ["init", "review", "goal", "automation", "compact"];

fn documents(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![(root.to_owned(), 0)];
    while let Some((folder, depth)) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        if depth > 0 && folder.join("SKILL.md").is_file() {
            found.push(folder.join("SKILL.md"));
            continue;
        }
        for path in entries.filter_map(Result::ok).map(|e| e.path()) {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if name.starts_with('.') || name == "node_modules" {
                continue;
            }
            if path.is_dir() && depth < 6 {
                pending.push((path, depth + 1));
            } else if depth == 0 && path.extension().is_some_and(|e| e == "md") {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

pub(crate) fn config_dir(home: &Path) -> PathBuf {
    // Synthetic workspaces use their own home and never consult the host's skill folder.
    if std::env::var_os("HOME").as_deref() == Some(home.as_os_str()) {
        if let Some(path) = std::env::var_os("OPENCODE_CONFIG_DIR")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        {
            return path;
        }
        if let Some(path) = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        {
            return path.join("opencode");
        }
    }
    home.join(".config/opencode")
}

pub(super) fn discover(
    locations: &SkillLocations,
    workspace: &Path,
) -> Result<Vec<SkillDescriptor>, ExecutionError> {
    let mut roots = Vec::new();
    let ancestors: Vec<_> = workspace
        .ancestors()
        .take_while(|folder| Some(*folder) != locations.home.as_deref())
        .collect();
    for folder in [".claude", ".agents"] {
        if let Some(home) = &locations.home {
            roots.push((home.join(folder).join("skills"), "Personal"));
        }
        for ancestor in ancestors.iter().rev() {
            roots.push((ancestor.join(folder).join("skills"), "Project"));
        }
    }
    if let Some(home) = &locations.home {
        roots.push((config_dir(home).join("skills"), "Personal"));
    }
    for ancestor in ancestors.iter().rev() {
        roots.push((ancestor.join(".opencode/skills"), "Project"));
    }
    let mut skills = BTreeMap::new();
    for (root, source) in roots {
        for path in documents(&root) {
            let named = if path.file_name().is_some_and(|n| n == "SKILL.md") {
                path.parent().and_then(Path::file_name)
            } else {
                path.file_stem()
            };
            let Some(id) = named.and_then(|n| n.to_str()).map(str::to_owned) else {
                continue;
            };
            let text = std::fs::read_to_string(&path)
                .map_err(|e| ExecutionError::with_source("Could not read skill metadata", e))?;
            let metadata = frontmatter(&text);
            let unavailable = if metadata.is_none() {
                Some("Invalid skill YAML frontmatter".into())
            } else if COMMANDS.contains(&id.as_str()) || id.contains(char::is_whitespace) {
                Some("OpenCode cannot invoke this skill by name".into())
            } else {
                None
            };
            let description = metadata
                .as_ref()
                .and_then(|m| m["description"].as_str())
                .unwrap_or_default()
                .trim()
                .to_owned();
            skills.insert(
                id.clone(),
                SkillDescriptor {
                    reference: SkillReference {
                        provider: Provider::OpenCode,
                        name: id.clone(),
                        path: path.canonicalize().map_err(|e| {
                            ExecutionError::with_source("Skill source is unavailable", e)
                        })?,
                        workspace: workspace.to_owned(),
                    },
                    command: id,
                    description,
                    source: source.into(),
                    unavailable,
                },
            );
        }
    }
    Ok(skills.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn later_sources_win_and_command_names_cannot_be_invoked() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let workspace = temp.path().join("work");
        let write = |path: PathBuf, description: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, format!("---\ndescription: {description}\n---\nBody")).unwrap();
        };
        write(home.join(".claude/skills/release/SKILL.md"), "old");
        write(workspace.join(".opencode/skills/release.md"), "new");
        write(
            home.join(".config/opencode/skills/team/compact/SKILL.md"),
            "no",
        );
        let found = discover(
            &SkillLocations {
                home: Some(home),
                claude_config: None,
            },
            &workspace,
        )
        .unwrap();
        let names: Vec<_> = found
            .iter()
            .map(|s| (s.reference.name.as_str(), s.description.as_str()))
            .collect();
        assert_eq!(names, [("compact", "no"), ("release", "new")]);
        assert!(found[0].unavailable.is_some());
        assert!(found[1].unavailable.is_none());
    }
}
