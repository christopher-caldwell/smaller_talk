//! The model is reusable across releases. The executable must match the running app exactly.
use crate::{CurlFetcher, Fetcher, ModelStore};
use flate2::read::GzDecoder;
use smaller_talk_application::{ModelError, SpeechModelStore};
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

pub const RELEASE_KEY: &str = include_str!("../../../release.pub");
const VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_HELPER: u64 = 128 * 1024 * 1024;
const DOWNLOADS: &str = "https://github.com/christopher-caldwell/smaller_talk/releases/download";

#[derive(Clone)]
pub struct Helper {
    root: PathBuf,
    local: Option<PathBuf>,
}
impl Helper {
    pub fn new(data: &Path) -> Self {
        // Development builds may run the sibling produced by cargo build --workspace.
        // An installed app always requires a signed download.
        let local = std::env::current_exe()
            .ok()
            .filter(|p| p.ends_with("smaller-talk-desktop"))
            .map(|p| p.with_file_name("smaller-talk-speech-helper"))
            .filter(|p| p.is_file());
        Self {
            root: data.join("speech-engine"),
            local,
        }
    }
    pub fn installed(&self) -> bool {
        let dir = self.root.join(VERSION);
        self.local.is_some()
            || (dir.join("speech").is_file() && dir.join("speech.minisig").is_file())
    }
    pub(crate) fn verified_path(&self) -> io::Result<PathBuf> {
        if let Some(local) = &self.local {
            return Ok(local.clone());
        }
        let path = verify(&self.root.join(VERSION), VERSION, RELEASE_KEY)?;
        // Retire old copies only after a newer app has verified its own engine.
        let current = gpui_updater_core::Version::parse(VERSION).unwrap();
        if let Ok(entries) = fs::read_dir(&self.root) {
            for dir in entries.flatten() {
                if gpui_updater_core::Version::parse(&dir.file_name().to_string_lossy())
                    .is_ok_and(|v| v < current)
                {
                    let _ = fs::remove_dir_all(dir.path());
                }
            }
        }
        Ok(path)
    }

    // Called only on explicit activation, or as part of an approved update for an existing pack.
    pub fn install(
        &self,
        version: &gpui_updater_core::Version,
        progress: &dyn Fn(u64),
    ) -> Result<(), String> {
        if self.local.is_some() {
            return Ok(());
        }
        self.fetch(&version.to_string(), &CurlFetcher, RELEASE_KEY, progress)
            .map_err(|e| format!("Could not install the speech engine. {e}"))
    }

    fn fetch(
        &self,
        version: &str,
        source: &dyn Fetcher,
        key: &str,
        progress: &dyn Fn(u64),
    ) -> io::Result<()> {
        let dest = self.root.join(version);
        if verify(&dest, version, key).is_ok() {
            return Ok(());
        }
        fs::create_dir_all(&self.root)?;
        let stage = tempfile::tempdir_in(&self.root)?;
        let dir = stage.path();
        let url = format!("{DOWNLOADS}/v{version}/Smaller-Talk-Speech-{version}-macos-arm64");
        source
            .fetch(
                &format!("{url}.minisig"),
                &dir.join("speech.minisig"),
                &|_| {},
            )
            .map_err(io::Error::other)?;
        let archive = dir.join("speech.gz");
        source
            .fetch(&format!("{url}.gz"), &archive, progress)
            .map_err(io::Error::other)?;
        let mut decoder = GzDecoder::new(fs::File::open(&archive)?).take(MAX_HELPER + 1);
        let mut file = fs::File::create_new(dir.join("speech"))?;
        if io::copy(&mut decoder, &mut file)? > MAX_HELPER {
            return Err(io::Error::other("Speech engine too large."));
        }
        drop(file);
        fs::remove_file(archive)?;
        let path = verify(dir, version, key)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        }
        // A valid installation was returned above. Only replace damaged files.
        if dest.exists() {
            fs::remove_dir_all(&dest)?;
        }
        fs::rename(dir, dest)
    }
}

fn verify(dir: &Path, version: &str, key: &str) -> io::Result<PathBuf> {
    let binary = dir.join("speech");
    let sig = fs::read_to_string(dir.join("speech.minisig"))?;
    let comment =
        gpui_updater_core::verify::verify_minisign_file(&binary, &[key], &sig).map_err(|_| {
            io::Error::other("Invalid speech signature. Remove and reinstall Read Aloud.")
        })?;
    if comment != format!("speech:{version}") {
        return Err(io::Error::other("Incorrect speech engine version."));
    }
    Ok(binary)
}

pub struct SpeechPack {
    helper: Helper,
    models: ModelStore,
}
impl SpeechPack {
    pub fn new(data: &Path, helper: Helper) -> Self {
        Self {
            helper,
            models: ModelStore::new(data),
        }
    }
}
impl SpeechModelStore for SpeechPack {
    fn directory(&self, id: &str) -> Option<PathBuf> {
        self.helper
            .installed()
            .then(|| self.models.directory(id))
            .flatten()
    }
    fn has_files(&self, id: &str) -> bool {
        self.models.directory(id).is_some() || self.helper.root.exists()
    }
    fn install(&self, id: &str, progress: &dyn Fn(u64, u64)) -> Result<(), ModelError> {
        if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            return Err(ModelError::Failed(
                "Read Aloud needs an Apple silicon Mac.".into(),
            ));
        }
        progress(0, 0);
        self.helper
            .install(
                &gpui_updater_core::Version::parse(VERSION).unwrap(),
                &|done| progress(done, 0),
            )
            .map_err(ModelError::Failed)?;
        if self.models.directory(id).is_none() {
            self.models.install(id, progress)?;
        }
        Ok(())
    }
    fn remove(&self, id: &str) -> Result<(), ModelError> {
        self.models.remove(id)?;
        match fs::remove_dir_all(&self.helper.root) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(ModelError::Failed(format!(
                "Could not remove speech engine: {e}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;

    // Disposable test key. This signature authenticates only the bytes "fixture" at 1.2.3.
    const KEY: &str = "RWQ+YzZbz7bjY5dPlpCGXYor3ULLlLERC8nr3TwLhTuc8JEq1xiNKf+t";
    const SIG: &str = "untrusted comment: signature from minisign secret key
RUQ+YzZbz7bjYxFGNZIAPm5ooHjHTeujQ5JK91kPu4yxMKEOg4PskZP+gOgi9Lyq2N0XiDHZu6fJisij2fw4m+oXXiEWta2r+wQ=
trusted comment: speech:1.2.3
WI8Gln/Ty5NMI0Ue/Vj8MP2p4Apa8R5w4Xcm34hYQ62MBVGc4fOPmw/UzsNmyll3T3U4kFTS+cy0ClvfXXYuBg==
";
    struct Fixture(&'static [u8]);
    impl Fetcher for Fixture {
        fn fetch(&self, url: &str, dest: &Path, _: &dyn Fn(u64)) -> Result<(), String> {
            if url.ends_with(".minisig") {
                fs::write(dest, SIG).unwrap();
            } else {
                assert!(url.ends_with("-macos-arm64.gz"));
                let mut gz = GzEncoder::new(fs::File::create(dest).unwrap(), Compression::fast());
                gz.write_all(self.0).unwrap();
                gz.finish().unwrap();
            }
            Ok(())
        }
    }

    #[test]
    fn only_install_and_run_an_authentic_matching_helper() {
        let data = tempfile::tempdir().unwrap();
        let helper = Helper::new(data.path());
        let dir = helper.root.join("1.2.3");
        let source = Fixture(b"fixture");
        assert!(
            helper
                .fetch("1.2.3", &Fixture(b"tampered"), KEY, &|_| {})
                .is_err()
        );
        assert!(!dir.exists());
        assert!(helper.fetch("1.2.4", &source, KEY, &|_| {}).is_err());
        assert!(!helper.root.join("1.2.4").exists());
        helper.fetch("1.2.3", &source, KEY, &|_| {}).unwrap();
        let path = verify(&dir, "1.2.3", KEY).unwrap();
        assert!(verify(&dir, "1.2.3", RELEASE_KEY).is_err());
        fs::write(path, b"changed after installation").unwrap();
        assert!(verify(&dir, "1.2.3", KEY).is_err());
    }

    #[test]
    fn a_model_without_a_helper_can_be_removed_without_a_download() {
        let data = tempfile::tempdir().unwrap();
        let id = smaller_talk_domain::SPEECH_MODELS[0].id;
        let pack = SpeechPack::new(data.path(), Helper::new(data.path()));
        assert!(!pack.has_files(id));
        let model = data.path().join("speech-models").join(id);
        fs::create_dir_all(&model).unwrap();
        for name in ["model.onnx", "voices.bin", "tokens.txt", "LICENSE"] {
            fs::write(model.join(name), b"test").unwrap();
        }
        assert!(pack.has_files(id));
        assert!(pack.directory(id).is_none());
        let dir = pack.helper.root.join(VERSION);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("speech"), b"test").unwrap();
        fs::write(dir.join("speech.minisig"), b"invalid").unwrap();
        assert!(pack.helper.verified_path().is_err());
        pack.remove(id).unwrap();
        assert!(!pack.has_files(id));
        assert!(!model.exists());
        assert!(!dir.exists());
    }
}
