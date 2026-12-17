//! Local speech model files: one deliberate download, a checked and atomic install, and removal.
//! The only network access in Read aloud is [`Fetcher::fetch`], called from `install`.
use sha2::{Digest, Sha256};
use smaller_talk_application::{ModelError, SpeechModelStore};
use smaller_talk_domain::SPEECH_MODELS;
use std::{
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
};

/// Files a model needs before it counts as installed.
const REQUIRED_FILES: [&str; 4] = ["model.onnx", "voices.bin", "tokens.txt", "LICENSE"];

#[derive(Clone, Debug)]
pub struct ModelSpec {
    pub id: String,
    pub url: String,
    pub sha256: String,
    pub size_bytes: u64,
}

/// Fetches one URL into one file. Everything else about a download is decided here, not there.
pub trait Fetcher: Send + Sync {
    fn fetch(&self, url: &str, destination: &Path, progress: &dyn Fn(u64)) -> Result<(), String>;
}

/// Stream the speech downloads over HTTPS only.
pub struct CurlFetcher;
impl Fetcher for CurlFetcher {
    fn fetch(&self, url: &str, destination: &Path, progress: &dyn Fn(u64)) -> Result<(), String> {
        if !url.starts_with("https://") {
            return Err("Model downloads must use HTTPS.".into());
        }
        let mut child = Command::new("/usr/bin/curl")
            .args([
                "--disable",
                "--max-filesize",
                if url.ends_with(".minisig") {
                    "16384"
                } else if url.ends_with(".gz") {
                    "134217728"
                } else {
                    "536870912"
                },
                "--fail",
                "--silent",
                "--show-error",
                "--location",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--max-redirs",
                "5",
                "--connect-timeout",
                "30",
                "--speed-limit",
                "1024",
                "--speed-time",
                "60",
                "--output",
            ])
            .arg(destination)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("The download could not start: {e}"))?;
        let mut stderr = child.stderr.take();
        let reader = std::thread::spawn(move || {
            let mut text = String::new();
            if let Some(pipe) = stderr.as_mut() {
                let _ = pipe.take(4096).read_to_string(&mut text);
            }
            text
        });
        let status = loop {
            if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                break status;
            }
            progress(fs::metadata(destination).map_or(0, |m| m.len()));
            std::thread::sleep(std::time::Duration::from_millis(250));
        };
        let message = reader.join().unwrap_or_default();
        if status.success() {
            progress(fs::metadata(destination).map_or(0, |m| m.len()));
            Ok(())
        } else {
            Err(format!("The download failed. {}", message.trim()))
        }
    }
}

pub struct ModelStore {
    root: PathBuf,
    specs: Vec<ModelSpec>,
    fetcher: Box<dyn Fetcher>,
    installing: Mutex<()>,
}

impl ModelStore {
    /// `root` is the app data directory; models live in `root/speech-models`.
    pub fn new(root: &Path) -> Self {
        let specs = SPEECH_MODELS
            .iter()
            .map(|m| ModelSpec {
                id: m.id.into(),
                url: m.url.into(),
                sha256: m.sha256.into(),
                size_bytes: m.size_bytes,
            })
            .collect();
        Self::with_fetcher(root, specs, Box::new(CurlFetcher))
    }

    pub fn with_fetcher(root: &Path, specs: Vec<ModelSpec>, fetcher: Box<dyn Fetcher>) -> Self {
        Self {
            root: root.join("speech-models"),
            specs,
            fetcher,
            installing: Mutex::new(()),
        }
    }

    fn model_path(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    fn spec(&self, id: &str) -> Result<&ModelSpec, ModelError> {
        self.specs
            .iter()
            .find(|s| s.id == id)
            .ok_or_else(|| ModelError::Failed("That model is not in the list.".into()))
    }
}

fn failed(message: impl Into<String>) -> ModelError {
    ModelError::Failed(message.into())
}

fn has_assets(dir: &Path) -> bool {
    REQUIRED_FILES
        .iter()
        .all(|name| fs::metadata(dir.join(name)).is_ok_and(|m| m.is_file() && m.len() > 0))
}

impl SpeechModelStore for ModelStore {
    fn directory(&self, id: &str) -> Option<PathBuf> {
        let dir = self.model_path(id);
        has_assets(&dir).then_some(dir)
    }

    fn install(&self, id: &str, progress: &dyn Fn(u64, u64)) -> Result<(), ModelError> {
        let spec = self.spec(id)?.clone();
        let _guard = self.installing.try_lock().map_err(|_| ModelError::Busy)?;
        fs::create_dir_all(&self.root)
            .map_err(|e| failed(format!("Could not prepare storage: {e}")))?;
        // Earlier attempts that were cut off leave only staging directories behind.
        clear_staging(&self.root);
        let staging = self.root.join(format!(".staging-{}", std::process::id()));
        let result = self.install_in(&spec, &staging, progress);
        let _ = fs::remove_dir_all(&staging);
        result
    }

    fn remove(&self, id: &str) -> Result<(), ModelError> {
        self.spec(id)?;
        let dir = self.model_path(id);
        match fs::remove_dir_all(&dir) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(failed(format!("The model could not be removed: {e}"))),
        }
    }
}

fn clear_staging(root: &Path) {
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with(".staging-") {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }
}

impl ModelStore {
    fn install_in(
        &self,
        spec: &ModelSpec,
        staging: &Path,
        progress: &dyn Fn(u64, u64),
    ) -> Result<(), ModelError> {
        let extract = staging.join("extract");
        fs::create_dir_all(&extract)
            .map_err(|e| failed(format!("Could not prepare storage: {e}")))?;
        let archive = staging.join("model.tar.bz2");
        self.fetcher
            .fetch(&spec.url, &archive, &|done| progress(done, spec.size_bytes))
            .map_err(failed)?;
        if sha256_of(&archive)
            .map_err(|e| failed(format!("The download could not be read: {e}")))?
            != spec.sha256
        {
            return Err(failed(
                "The download did not match its expected checksum and was discarded.",
            ));
        }
        check_archive_listing(&archive, &spec.id)?;
        let status = Command::new("/usr/bin/tar")
            .arg("-xf")
            .arg(&archive)
            .arg("-C")
            .arg(&extract)
            .args(["--no-same-owner", "--no-same-permissions"])
            // Skip legacy phonemizer data, dictionaries and unrelated language assets.
            .args(REQUIRED_FILES.map(|name| format!("{}/{name}", spec.id)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| failed(format!("The archive could not be opened: {e}")))?;
        if !status.success() {
            return Err(failed(
                "The archive is missing required files or could not be unpacked.",
            ));
        }
        let unpacked = extract.join(&spec.id);
        reject_links(&unpacked)?;
        if !has_assets(&unpacked) {
            return Err(failed(
                "The download is missing required model files and was discarded.",
            ));
        }
        // Publish by renaming, so a working install is only replaced by a complete one.
        let target = self.model_path(&spec.id);
        let backup = staging.join("previous");
        let replaced = target.exists();
        if replaced {
            fs::rename(&target, &backup)
                .map_err(|e| failed(format!("The old copy could not be replaced: {e}")))?;
        }
        if let Err(e) = fs::rename(&unpacked, &target) {
            if replaced {
                let _ = fs::rename(&backup, &target);
            }
            return Err(failed(format!("The model could not be installed: {e}")));
        }
        Ok(())
    }
}

fn sha256_of(path: &Path) -> std::io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// List the archive before unpacking it. Only plain files and directories inside one top
/// directory named for the model may appear.
fn check_archive_listing(archive: &Path, id: &str) -> Result<(), ModelError> {
    let output = Command::new("/usr/bin/tar")
        .arg("-tvf")
        .arg(archive)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| failed(format!("The archive could not be opened: {e}")))?;
    if !output.status.success() {
        return Err(failed(
            "The download is not a readable archive and was discarded.",
        ));
    }
    let listing = String::from_utf8(output.stdout)
        .map_err(|_| failed("The archive has unreadable file names and was discarded."))?;
    let unsafe_archive = || failed("The archive contains unsafe entries and was discarded.");
    let mut entries = 0;
    for line in listing.lines() {
        let (kind, name) = parse_listing_line(line).ok_or_else(unsafe_archive)?;
        if kind != '-' && kind != 'd' {
            return Err(unsafe_archive());
        }
        let path = Path::new(name);
        let mut parts = path.components();
        let top_ok = matches!(parts.next(), Some(Component::Normal(top)) if top == id);
        if !top_ok
            || !parts.all(|part| matches!(part, Component::Normal(_)))
            || name.chars().any(char::is_control)
        {
            return Err(unsafe_archive());
        }
        entries += 1;
    }
    if entries == 0 {
        return Err(unsafe_archive());
    }
    Ok(())
}

/// One `tar -tv` line: mode, links, owner, group, size, month, day, time or year, then the name.
fn parse_listing_line(line: &str) -> Option<(char, &str)> {
    let kind = line.chars().next()?;
    let mut rest = line;
    for _ in 0..8 {
        rest = rest.trim_start();
        let end = rest.find(char::is_whitespace)?;
        rest = &rest[end..];
    }
    let name = rest.trim_start();
    (!name.is_empty()).then_some((kind, name))
}

/// After unpacking, nothing but plain files and directories may exist.
fn reject_links(dir: &Path) -> Result<(), ModelError> {
    let entries = fs::read_dir(dir)
        .map_err(|_| failed("The download did not contain the model and was discarded."))?;
    for entry in entries {
        let entry = entry.map_err(|e| failed(e.to_string()))?;
        let kind = entry.file_type().map_err(|e| failed(e.to_string()))?;
        if kind.is_dir() {
            reject_links(&entry.path())?;
        } else if !kind.is_file() {
            return Err(failed("The archive contains links and was discarded."));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    /// Hands out a prepared file and counts how often the network would have been used.
    struct Fixture {
        archive: Mutex<Option<PathBuf>>,
        requests: Arc<AtomicUsize>,
    }
    impl Fetcher for Fixture {
        fn fetch(&self, _: &str, destination: &Path, progress: &dyn Fn(u64)) -> Result<(), String> {
            self.requests.fetch_add(1, Ordering::SeqCst);
            let source = self.archive.lock().unwrap().clone().ok_or("offline")?;
            fs::copy(source, destination).map_err(|e| e.to_string())?;
            progress(1);
            Ok(())
        }
    }

    const ID: &str = "tiny-model";

    fn tar(dir: &Path, name: &str, base: &Path, extra: &[&str]) -> PathBuf {
        let out = dir.join(name);
        let status = Command::new("/usr/bin/tar")
            .args(["-cjPf"])
            .arg(&out)
            .arg("-C")
            .arg(base)
            .args(extra)
            .status()
            .unwrap();
        assert!(status.success());
        out
    }

    fn model_tree(base: &Path, skip: Option<&str>) {
        let root = base.join(ID);
        fs::create_dir_all(root.join("espeak-ng-data")).unwrap();
        fs::write(root.join("espeak-ng-data/voice"), "v").unwrap();
        for name in REQUIRED_FILES {
            if Some(name) != skip {
                fs::write(root.join(name), name).unwrap();
            }
        }
    }

    struct Rig {
        dir: tempfile::TempDir,
        store: ModelStore,
        requests: Arc<AtomicUsize>,
        archive: Arc<Mutex<Option<PathBuf>>>,
    }

    fn rig(archive: Option<(&Path, bool)>) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let requests = Arc::new(AtomicUsize::new(0));
        let spec_hash = archive.map_or("0".repeat(64), |(path, good)| {
            if good {
                sha256_of(path).unwrap()
            } else {
                "f".repeat(64)
            }
        });
        let fixture = Fixture {
            archive: Mutex::new(archive.map(|(p, _)| p.to_owned())),
            requests: requests.clone(),
        };
        let shared = Arc::new(Mutex::new(fixture.archive.lock().unwrap().clone()));
        let store = ModelStore::with_fetcher(
            dir.path(),
            vec![ModelSpec {
                id: ID.into(),
                url: "https://example.invalid/m.tar.bz2".into(),
                sha256: spec_hash,
                size_bytes: 1,
            }],
            Box::new(fixture),
        );
        Rig {
            dir,
            store,
            requests,
            archive: shared,
        }
    }

    fn scratch() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn nothing_is_requested_until_install_and_a_good_archive_installs() {
        let work = scratch();
        model_tree(work.path(), None);
        let good = tar(work.path(), "good.tar.bz2", work.path(), &[ID]);
        let r = rig(Some((&good, true)));
        assert!(r.store.directory(ID).is_none());
        assert_eq!(r.requests.load(Ordering::SeqCst), 0);
        r.store.install(ID, &|_, _| {}).unwrap();
        assert_eq!(r.requests.load(Ordering::SeqCst), 1);
        let installed = r.store.directory(ID).unwrap();
        assert!(!installed.join("espeak-ng-data").exists());
        // Staging is gone, and looking again or restarting asks for nothing.
        assert!(
            !fs::read_dir(r.dir.path().join("speech-models"))
                .unwrap()
                .any(|e| e.unwrap().file_name().to_string_lossy().starts_with('.'))
        );
        assert_eq!(r.requests.load(Ordering::SeqCst), 1);
        r.store.remove(ID).unwrap();
        assert!(r.store.directory(ID).is_none());
        assert_eq!(r.requests.load(Ordering::SeqCst), 1);
        let _ = &r.archive;
    }

    #[test]
    fn bad_hash_bad_archive_and_missing_assets_leave_an_existing_install_alone() {
        let work = scratch();
        model_tree(work.path(), None);
        let good = tar(work.path(), "good.tar.bz2", work.path(), &[ID]);
        let r = rig(Some((&good, true)));
        r.store.install(ID, &|_, _| {}).unwrap();
        let marker = r.store.directory(ID).unwrap().join("tokens.txt");
        fs::write(&marker, "installed").unwrap();

        let attempt = |archive: &Path, good_hash: bool| {
            let store = ModelStore::with_fetcher(
                r.dir.path(),
                vec![ModelSpec {
                    id: ID.into(),
                    url: "https://example.invalid/m".into(),
                    sha256: if good_hash {
                        sha256_of(archive).unwrap()
                    } else {
                        "e".repeat(64)
                    },
                    size_bytes: 1,
                }],
                Box::new(Fixture {
                    archive: Mutex::new(Some(archive.to_owned())),
                    requests: r.requests.clone(),
                }),
            );
            store.install(ID, &|_, _| {})
        };
        assert!(
            attempt(&good, false)
                .unwrap_err()
                .to_string()
                .contains("checksum")
        );
        let garbage = work.path().join("garbage.tar.bz2");
        fs::write(&garbage, b"not an archive").unwrap();
        assert!(
            attempt(&garbage, true)
                .unwrap_err()
                .to_string()
                .contains("archive")
        );
        let sparse = scratch();
        model_tree(sparse.path(), Some("model.onnx"));
        let missing = tar(work.path(), "missing.tar.bz2", sparse.path(), &[ID]);
        assert!(
            attempt(&missing, true)
                .unwrap_err()
                .to_string()
                .contains("missing")
        );
        assert_eq!(fs::read_to_string(&marker).unwrap(), "installed");
        assert!(r.store.directory(ID).is_some());
        // A later good attempt replaces it completely.
        attempt(&good, true).unwrap();
        assert_eq!(fs::read_to_string(&marker).unwrap(), "tokens.txt");
    }

    #[test]
    fn traversal_and_links_are_refused_before_anything_is_unpacked() {
        let work = scratch();
        let base = work.path().join("base");
        fs::create_dir_all(&base).unwrap();
        model_tree(&base, None);
        fs::write(work.path().join("outside.txt"), "x").unwrap();
        let traversal = tar(work.path(), "t.tar.bz2", &base, &[ID, "../outside.txt"]);
        let r = rig(Some((&traversal, true)));
        let error = r.store.install(ID, &|_, _| {}).unwrap_err().to_string();
        assert!(error.contains("unsafe"), "{error}");
        assert!(!r.dir.path().join("outside.txt").exists());

        std::os::unix::fs::symlink("/etc", base.join(ID).join("link")).unwrap();
        let linked = tar(work.path(), "l.tar.bz2", &base, &[ID]);
        let r = rig(Some((&linked, true)));
        let error = r.store.install(ID, &|_, _| {}).unwrap_err().to_string();
        assert!(error.contains("unsafe"), "{error}");
        assert!(r.store.directory(ID).is_none());
    }

    #[test]
    fn failed_downloads_can_be_retried_by_hand_and_only_one_install_runs() {
        let r = rig(None);
        assert!(r.store.install(ID, &|_, _| {}).is_err());
        assert_eq!(r.requests.load(Ordering::SeqCst), 1);
        assert!(r.store.install(ID, &|_, _| {}).is_err());
        assert_eq!(
            r.requests.load(Ordering::SeqCst),
            2,
            "one request per deliberate attempt"
        );
        let _held = r.store.installing.lock().unwrap();
        assert!(matches!(
            r.store.install(ID, &|_, _| {}),
            Err(ModelError::Busy)
        ));
        assert_eq!(r.requests.load(Ordering::SeqCst), 2);
        assert!(r.store.install("unknown", &|_, _| {}).is_err());
    }

    #[test]
    fn listing_lines_parse_names_with_spaces_and_reject_odd_lines() {
        let line = "-rw-r--r--  0 user  staff  12 Sep 10 13:43 tiny-model/a file.txt";
        assert_eq!(
            parse_listing_line(line),
            Some(('-', "tiny-model/a file.txt"))
        );
        assert_eq!(parse_listing_line("garbage"), None);
    }
}
