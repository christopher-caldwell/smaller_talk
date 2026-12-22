use super::*;
use std::{cell::RefCell, io::Cursor, os::unix::fs::PermissionsExt};

struct Temp {
    _folder: tempfile::TempDir,
    data: PathBuf,
    source: PathBuf,
    project: PathBuf,
}

impl Temp {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let (data, source, project) =
            (root.join("data"), root.join("my source"), root.join("proj"));
        for dir in [&data, &source, &project] {
            fs::create_dir_all(dir).unwrap();
        }
        Self {
            _folder: folder,
            data,
            source,
            project,
        }
    }

    fn inbox(&self, chat: u128) -> Result<ChatBinding, String> {
        Ok(ChatBinding {
            chat: Uuid::from_u128(chat),
            chat_title: "Inbox {package}".into(),
            project_name: Some("P".into()),
            project: Some(self.project.clone()),
        })
    }

    fn folder(&self) -> PackageSource {
        PackageSource::Folder {
            path: self.source.clone(),
        }
    }

    /// Write the source package: a paired panel and chat helper.
    fn package(&self, version: &str, body: &str) {
        fs::write(self.source.join("run.sh"), body).unwrap();
        fs::set_permissions(
            self.source.join("run.sh"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        fs::write(self.source.join(MANIFEST), manifest(version).to_string()).unwrap();
    }

    fn install(&self, packages: &Packages, chat: u128) -> Record {
        let staged = packages.stage(&self.folder(), &NoFetch).unwrap();
        let review = packages.review(&staged, self.inbox(chat)).unwrap();
        packages
            .install(&staged, &review, review.settings.clone(), false)
            .unwrap()
    }
}

fn manifest(version: &str) -> serde_json::Value {
    serde_json::json!({
        "schema": 1, "id": "demo", "name": "Demo", "version": version,
        "protocols": {"panel": 1, "chat": 1},
        "files": ["run.sh"],
        "settings": [{"name": "tool", "label": "Tool", "kind": "executable", "suggest": ["/bin/sh"]}],
        "panel": {"id": "demo-panel", "name": "Demo", "command": "{setting:tool}",
                  "args": ["{package}/run.sh", "{project}", "{chat_title}"]},
        "chat": {"id": "demo-chat", "command": "{package}/run.sh", "args": ["{chat}"], "paired": true}
    })
}

struct NoFetch;
impl Fetch for NoFetch {
    fn fetch(&self, url: &str, _: u64) -> Result<Vec<u8>, String> {
        panic!("unexpected download of {url}")
    }
}

#[test]
fn a_folder_install_copies_listed_files_and_starts_from_the_copy_without_running_it() {
    let temp = Temp::new();
    let marker = temp.project.join("ran");
    temp.package("1", &format!("#!/bin/sh\ntouch '{}'\n", marker.display()));
    fs::write(temp.source.join("secret.env"), "not listed").unwrap();
    let packages = Packages::open(&temp.data);
    let record = temp.install(&packages, 7);
    assert!(!marker.exists());

    let copy = temp
        .data
        .join("extensions/files")
        .join(record.files.unwrap());
    assert!(!copy.join("secret.env").exists());
    fs::remove_dir_all(&temp.source).unwrap();
    let launches = packages.launches();
    assert!(launches.problems.is_empty(), "{:?}", launches.problems);
    let panel = &launches.panels[0];
    assert_eq!(panel.command, Path::new("/bin/sh"));
    assert_eq!(panel.args[0], copy.join("run.sh").to_str().unwrap());
    // Substituted text is not expanded again.
    assert_eq!(panel.args[2], "Inbox {package}");
    let (id, chat) = launches.chat.unwrap();
    assert_eq!((id.as_str(), chat.chat), ("demo", Uuid::from_u128(7)));
    assert_eq!(chat.panel.as_deref(), Some("demo-panel"));
    assert!(!chat.share_thread_history);
}

#[test]
fn a_cancelled_review_leaves_nothing_behind() {
    let temp = Temp::new();
    temp.package("1", "#!/bin/sh\n");
    let packages = Packages::open(&temp.data);
    drop(packages.stage(&temp.folder(), &NoFetch).unwrap());
    let staging = temp.data.join("extensions/staging");
    assert_eq!(fs::read_dir(staging).unwrap().count(), 0);
    assert!(packages.records().0.is_empty());
}

#[test]
fn manual_setups_reserve_their_ids_even_when_broken_and_are_not_touched() {
    let temp = Temp::new();
    temp.package("1", "#!/bin/sh\n");
    let packages = Packages::open(&temp.data);
    let refused = |packages: &Packages| {
        let staged = packages.stage(&temp.folder(), &NoFetch).unwrap();
        packages.review(&staged, temp.inbox(1)).unwrap_err()
    };
    // A chat file that names a panel which is not there.
    let chat = temp.data.join("chat-extension.json");
    fs::write(&chat, r#"{"id":"mine","panel":"demo-panel"}"#).unwrap();
    assert!(refused(&packages).contains("demo-panel"));
    fs::write(&chat, "not json").unwrap();
    assert!(refused(&packages).contains("only one chat helper"));
    fs::remove_file(&chat).unwrap();
    fs::create_dir(temp.data.join("panels")).unwrap();
    fs::write(temp.data.join("panels/demo-panel.json"), "broken").unwrap();
    assert!(refused(&packages).contains("manual"));
    assert_eq!(
        fs::read(temp.data.join("panels/demo-panel.json")).unwrap(),
        b"broken"
    );
}

#[test]
fn a_manual_file_added_later_wins_at_startup() {
    let temp = Temp::new();
    temp.package("1", "#!/bin/sh\n");
    let packages = Packages::open(&temp.data);
    temp.install(&packages, 1);
    fs::write(temp.data.join("chat-extension.json"), "{}").unwrap();
    let launches = packages.launches();
    assert!(launches.chat.is_none() && launches.panels.is_empty());
    assert!(launches.problems["demo"].contains("manual"));
}

#[test]
fn update_disable_uninstall_and_reinstall_keep_the_approved_identity() {
    let temp = Temp::new();
    temp.package("1", "#!/bin/sh\n# one\n");
    let packages = Packages::open(&temp.data);
    let first = temp.install(&packages, 1);
    packages.set_enabled("demo", false).unwrap();
    assert!(packages.launches().panels.is_empty());

    temp.package("2", "#!/bin/sh\n# two\n");
    let staged = packages.stage(&temp.folder(), &NoFetch).unwrap();
    // Typed in another chat: the binding does not move.
    let review = packages.review(&staged, temp.inbox(2)).unwrap();
    assert!(review.is_update() && !review.reconnect);
    assert_eq!(review.binding, first.binding);
    assert!(review.changes.contains(&"Version 1 → 2".to_owned()));
    assert!(review.changes.contains(&"Changed run.sh".to_owned()));
    let second = packages
        .install(&staged, &review, review.settings.clone(), false)
        .unwrap();
    assert_eq!(second.state, PackageState::Disabled);

    // The old copy stays for this run and goes at the next start.
    let old = temp
        .data
        .join("extensions/files")
        .join(first.files.unwrap());
    assert!(old.exists());
    drop(staged);
    drop(packages);
    let packages = Packages::open(&temp.data);
    assert!(!old.exists());

    packages.uninstall("demo").unwrap();
    assert!(temp.source.join("run.sh").exists());
    assert!(packages.set_enabled("demo", true).is_err());
    let staged = packages.stage(&temp.folder(), &NoFetch).unwrap();
    assert!(packages.review(&staged, temp.inbox(1)).unwrap().reconnect);
    assert!(!packages.review(&staged, temp.inbox(2)).unwrap().reconnect);
    assert!(packages.review(&staged, Err("open a chat".into())).is_err());

    // The same id from somewhere else is refused.
    let other = temp.data.join("other");
    fs::create_dir(&other).unwrap();
    for name in ["run.sh", MANIFEST] {
        fs::copy(temp.source.join(name), other.join(name)).unwrap();
    }
    let staged = packages
        .stage(&PackageSource::Folder { path: other }, &NoFetch)
        .unwrap();
    let refused = packages.review(&staged, temp.inbox(1)).unwrap_err();
    assert!(refused.contains("different source"), "{refused}");
}

#[test]
fn a_second_package_cannot_take_the_reserved_ids() {
    let temp = Temp::new();
    temp.package("1", "#!/bin/sh\n");
    let packages = Packages::open(&temp.data);
    temp.install(&packages, 1);
    packages.uninstall("demo").unwrap();
    let mut value = manifest("1");
    value["id"] = "other".into();
    fs::write(temp.source.join(MANIFEST), value.to_string()).unwrap();
    let staged = packages.stage(&temp.folder(), &NoFetch).unwrap();
    assert!(packages.review(&staged, temp.inbox(1)).is_err());
}

#[test]
fn packages_cannot_reach_outside_their_folder() {
    let temp = Temp::new();
    temp.package("1", "#!/bin/sh\n");
    let packages = Packages::open(&temp.data);
    fs::remove_file(temp.source.join("run.sh")).unwrap();
    std::os::unix::fs::symlink("/bin/sh", temp.source.join("run.sh")).unwrap();
    let why = packages.stage(&temp.folder(), &NoFetch).err().unwrap();
    assert!(why.contains("link"), "{why}");
    for path in ["../x", "/x", "a/../b", "a//b", "./a", "extension.json"] {
        let mut value = manifest("1");
        value["files"] = serde_json::json!([path]);
        assert!(
            Manifest::parse(value.to_string().as_bytes()).is_err(),
            "{path}"
        );
    }
    let mut value = manifest("1");
    value["panel"]["args"] = serde_json::json!(["{setting:nope}"]);
    assert!(Manifest::parse(value.to_string().as_bytes()).is_err());
}

#[test]
fn sources_are_full_paths_or_github_repositories() {
    let home = Path::new("/Users/x");
    let parse = |text| PackageSource::parse(text, Some(home));
    assert_eq!(
        parse("~/My Code/a b").unwrap(),
        PackageSource::Folder {
            path: home.join("My Code/a b")
        }
    );
    assert_eq!(
        parse("https://github.com/owner/repo.git/")
            .unwrap()
            .to_string(),
        "https://github.com/owner/repo"
    );
    for bad in [
        "relative/path",
        "http://github.com/o/r",
        "https://example.com/o/r",
        "https://github.com/o",
        "https://github.com/o/r/releases",
        "https://github.com/../r",
    ] {
        assert!(parse(bad).is_err(), "{bad}");
    }
}

/// A release served from memory.
struct Release {
    assets: BTreeMap<&'static str, Vec<u8>>,
    asked: RefCell<Vec<String>>,
}

impl Fetch for Release {
    fn fetch(&self, url: &str, limit: u64) -> Result<Vec<u8>, String> {
        let name = url
            .strip_prefix("https://github.com/o/r/releases/latest/download/")
            .unwrap();
        self.asked.borrow_mut().push(name.to_owned());
        let bytes = self.assets.get(name).ok_or("Not found")?;
        assert!(bytes.len() as u64 <= limit);
        Ok(bytes.clone())
    }
}

fn archive(extra: impl FnOnce(&mut tar::Builder<flate2::write::GzEncoder<Vec<u8>>>)) -> Vec<u8> {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut builder = tar::Builder::new(encoder);
    let manifest = manifest("1").to_string();
    for (name, mode, bytes) in [
        (MANIFEST, 0o644, manifest.as_bytes()),
        ("./run.sh", 0o755, b"#!/bin/sh\n".as_slice()),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(mode);
        builder.append_data(&mut header, name, bytes).unwrap();
    }
    extra(&mut builder);
    builder.into_inner().unwrap().finish().unwrap()
}

fn release(key: &minisign::KeyPair, archive: Vec<u8>) -> Release {
    let signature = minisign::sign(None, &key.sk, Cursor::new(&archive), None, None)
        .unwrap()
        .into_string();
    let public = format!("untrusted comment: test\n{}\n", key.pk.to_base64());
    Release {
        assets: BTreeMap::from([
            (ARCHIVE_ASSET, archive),
            (SIGNATURE_ASSET, signature.into_bytes()),
            (KEY_ASSET, public.into_bytes()),
        ]),
        asked: Default::default(),
    }
}

#[test]
fn a_signed_release_installs_and_later_releases_must_use_the_pinned_key() {
    let temp = Temp::new();
    let packages = Packages::open(&temp.data);
    let source = PackageSource::parse("https://github.com/o/r", None).unwrap();
    let key = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
    let staged = packages
        .stage(&source, &release(&key, archive(|_| {})))
        .unwrap();
    assert_eq!(staged.key.as_deref(), Some(key.pk.to_base64().as_str()));
    assert_eq!(fingerprint(&key.pk.to_base64()).len(), 16);
    let review = packages.review(&staged, temp.inbox(1)).unwrap();
    packages
        .install(&staged, &review, review.settings.clone(), false)
        .unwrap();
    assert!(packages.launches().chat.is_some());

    let same = release(&key, archive(|_| {}));
    packages.stage(&source, &same).unwrap();
    assert!(!same.asked.borrow().iter().any(|a| a == KEY_ASSET));

    // Another key, even when the release publishes it.
    let other = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
    let why = packages
        .stage(&source, &release(&other, archive(|_| {})))
        .err()
        .unwrap();
    assert!(why.contains("pinned"), "{why}");
    // Uninstalling does not forget the key.
    packages.uninstall("demo").unwrap();
    assert!(
        packages
            .stage(&source, &release(&other, archive(|_| {})))
            .is_err()
    );
}

#[test]
fn bad_downloads_change_nothing() {
    let temp = Temp::new();
    let packages = Packages::open(&temp.data);
    let source = PackageSource::parse("https://github.com/o/r", None).unwrap();
    let key = minisign::KeyPair::generate_unencrypted_keypair().unwrap();

    let mut tampered = release(&key, archive(|_| {}));
    tampered.assets.get_mut(ARCHIVE_ASSET).unwrap().push(0);
    assert!(packages.stage(&source, &tampered).is_err());

    let mut unsigned = release(&key, archive(|_| {}));
    unsigned.assets.remove(SIGNATURE_ASSET);
    assert!(packages.stage(&source, &unsigned).is_err());

    let link = archive(|builder| {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        builder
            .append_link(&mut header, "link", "/etc/passwd")
            .unwrap();
    });
    assert!(packages.stage(&source, &release(&key, link)).is_err());

    let outside = archive(|builder| {
        let mut header = tar::Header::new_gnu();
        // `append_data` refuses such a name, so write it into the header.
        header.as_old_mut().name[..7].copy_from_slice(b"../evil");
        header.set_size(1);
        header.set_cksum();
        builder.append(&header, b"x".as_slice()).unwrap();
    });
    assert!(packages.stage(&source, &release(&key, outside)).is_err());

    assert!(packages.records().0.is_empty());
    let staging = temp.data.join("extensions/staging");
    assert!(fs::read_dir(staging).map_or(true, |mut d| d.next().is_none()));
}

#[test]
fn cleanup_preserves_unrelated_files_and_unreadable_registrations() {
    let temp = Temp::new();
    for group in ["files", "staging"] {
        let path = temp.data.join("extensions").join(group).join("personal");
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join(MANIFEST), "mine").unwrap();
        drop(Packages::open(&temp.data));
        assert!(path.join(MANIFEST).is_file());
    }
    temp.package("1", "#!/bin/sh\n");
    let packages = Packages::open(&temp.data);
    let record = temp.install(&packages, 1);
    let copy = packages.root().join("files").join(record.files.unwrap());
    let records = packages.root().join("records");
    drop(packages);
    fs::rename(&records, records.with_extension("saved")).unwrap();
    fs::write(&records, "unreadable directory").unwrap();
    let packages = Packages::open(&temp.data);
    assert!(!packages.records().1.is_empty());
    assert!(copy.exists());
}

#[test]
fn broken_update_cannot_replace_working_copy() {
    let temp = Temp::new();
    temp.package("1", "#!/bin/sh\n");
    let packages = Packages::open(&temp.data);
    let before = temp.install(&packages, 1);
    temp.package("2", "missing executable flag");
    fs::set_permissions(
        temp.source.join("run.sh"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let staged = packages.stage(&temp.folder(), &NoFetch).unwrap();
    let review = packages.review(&staged, temp.inbox(1)).unwrap();
    assert!(
        packages
            .install(&staged, &review, review.settings.clone(), false)
            .unwrap_err()
            .contains("executable")
    );
    assert_eq!(packages.record("demo"), Some(before));
    assert!(packages.launches().chat.is_some());
}

#[test]
fn an_optional_file_can_be_omitted_and_preserves_a_previous_choice() {
    let temp = Temp::new();
    temp.package("1", "#!/bin/sh\n");
    let mut value = manifest("1");
    value["description"] = "Take notes in a project.".into();
    value["settings"][0]["suggest"] = serde_json::json!([temp.source.join(MANIFEST), "/bin/sh"]);
    value["settings"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
            "name":"import", "label":"Previous setup", "kind":"file","optional":true
        }));
    value["panel"]["args"] = serde_json::json!(["--import={setting:import}", "{data}"]);
    value["chat"]["args"] = value["panel"]["args"].clone();
    fs::write(temp.source.join(MANIFEST), value.to_string()).unwrap();
    let packages = Packages::open(&temp.data);
    let first = temp.install(&packages, 1);
    assert!(!first.settings.contains_key("import"));
    let launched = packages.launches();
    let panel = &launched.panels[0];
    assert_eq!(panel.command, Path::new("/bin/sh"));
    assert_eq!(panel.args[0], "--import=");
    assert_eq!(
        panel.args[1],
        temp.data.join("extensions/data/demo").to_str().unwrap()
    );
    assert_eq!(panel.args, launched.chat.unwrap().1.args);

    let file = temp.project.join("old setup");
    fs::write(&file, "existing").unwrap();
    let staged = packages.stage(&temp.folder(), &NoFetch).unwrap();
    let review = packages.review(&staged, temp.inbox(2)).unwrap();
    let mut settings = review.settings.clone();
    settings.insert("import".into(), file.clone());
    packages.install(&staged, &review, settings, false).unwrap();
    assert_eq!(temp.install(&packages, 2).settings["import"], file);
    assert_eq!(
        packages.launches().panels[0].args[0],
        format!("--import={}", file.display())
    );
    fs::remove_file(file).unwrap();
    assert!(packages.launches().problems.contains_key("demo"));
    let staged = packages.stage(&temp.folder(), &NoFetch).unwrap();
    let review = packages.review(&staged, temp.inbox(1)).unwrap();
    assert!(!review.settings.contains_key("import"));
    assert!(review.previous.unwrap().settings.contains_key("import"));
}

impl Temp {
    fn skill_package(&self, version: &str) {
        self.package(version, "#!/bin/sh\n");
        let mut spec = manifest(version);
        spec["files"] = serde_json::json!(["run.sh", "skills/demo/SKILL.md"]);
        fs::write(self.source.join(MANIFEST), spec.to_string()).unwrap();
        let skill = self.source.join("skills/demo");
        fs::create_dir_all(&skill).unwrap();
        fs::write(
            skill.join("SKILL.md"),
            format!("---\nname: demo\ndescription: Test skill\n---\nVersion {version}"),
        )
        .unwrap();
    }

    fn skill_store(&self) -> Packages {
        Packages::open(&self.data).with_skill_locations(crate::SkillLocations {
            home: Some(self.data.join("home")),
            claude_config: Some(self.data.join("custom Claude")),
        })
    }
}

#[test]
fn skill_choices_survive_updates_and_disable_without_replacing_personal_files() {
    let temp = Temp::new();
    temp.package("1", "#!/bin/sh\n");
    let packages = temp.skill_store();
    temp.install(&packages, 7);
    temp.skill_package("2");
    let codex = temp.data.join("home/.agents/skills/demo");
    let claude = temp.data.join("custom Claude/skills/demo");
    let staged = packages.stage(&temp.folder(), &NoFetch).unwrap();
    let mut review = packages.review(&staged, temp.inbox(7)).unwrap();
    review.skills.insert(Provider::Claude, Some(true));
    packages
        .install(&staged, &review, review.settings.clone(), false)
        .unwrap();
    assert!(claude.is_symlink() && !codex.exists());
    temp.skill_package("3");
    temp.install(&packages, 7);
    let packages = temp.skill_store();
    assert!(
        fs::read_to_string(claude.join("SKILL.md"))
            .unwrap()
            .ends_with("Version 3")
    );
    assert!(!codex.exists());
    packages.set_enabled("demo", false).unwrap();
    assert!(!claude.is_symlink());
    packages.set_enabled("demo", true).unwrap();
    assert!(claude.is_symlink());
    fs::remove_file(&claude).unwrap();
    fs::create_dir(&claude).unwrap();
    fs::write(claude.join("SKILL.md"), "personal").unwrap();
    let staged = packages.stage(&temp.folder(), &NoFetch).unwrap();
    let review = packages.review(&staged, temp.inbox(7)).unwrap();
    assert_eq!(review.skills[&Provider::Claude], None);
    packages.uninstall("demo").unwrap();
    assert_eq!(
        fs::read_to_string(claude.join("SKILL.md")).unwrap(),
        "personal"
    );
}

#[test]
fn a_late_collision_rolls_back_the_other_provider_and_the_saved_record() {
    let temp = Temp::new();
    let packages = temp.skill_store();
    temp.skill_package("1");
    let install = |staged: &Staged, review: &Review| {
        packages.install(staged, review, review.settings.clone(), false)
    };
    let staged = packages.stage(&temp.folder(), &NoFetch).unwrap();
    let mut review = packages.review(&staged, temp.inbox(1)).unwrap();
    review.skills.insert(Provider::Codex, Some(true));
    let old = install(&staged, &review).unwrap();
    let codex = temp.data.join("home/.agents/skills/demo");
    let claude = temp.data.join("custom Claude/skills/demo");
    let original = fs::read_link(&codex).unwrap();
    temp.skill_package("2");
    let staged = packages.stage(&temp.folder(), &NoFetch).unwrap();
    let mut review = packages.review(&staged, temp.inbox(1)).unwrap();
    review.skills.insert(Provider::Claude, Some(true));
    fs::create_dir_all(claude.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink("personal", &claude).unwrap();
    assert!(install(&staged, &review).is_err());
    assert_eq!(packages.record("demo"), Some(old));
    assert_eq!(fs::read_link(&codex).unwrap(), original);
    assert_eq!(fs::read_link(&claude).unwrap(), Path::new("personal"));
    review.skills.insert(Provider::Claude, Some(false));
    install(&staged, &review).unwrap();
    assert_ne!(fs::read_link(&codex).unwrap(), original);
    temp.package("3", "#!/bin/sh\n");
    temp.install(&packages, 1);
    assert!(!codex.is_symlink());
    assert!(claude.is_symlink());
}
