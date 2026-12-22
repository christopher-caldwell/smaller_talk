//! Reading a package's files from a folder or a signed GitHub release archive.
use super::manifest::{Manifest, is_contained};
use minisign_verify::{PublicKey, Signature};
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Component, Path},
    time::Duration,
};

/// The three assets a repository's latest release must carry.
pub const ARCHIVE_ASSET: &str = "smaller-talk-extension.tar.gz";
pub const SIGNATURE_ASSET: &str = "smaller-talk-extension.tar.gz.minisig";
pub const KEY_ASSET: &str = "smaller-talk-extension.pub";

const MAX_ARCHIVE: u64 = 20 * 1024 * 1024;
const MAX_TEXT: u64 = 4 * 1024;
const MAX_FILE: u64 = 10 * 1024 * 1024;
const MAX_TOTAL: u64 = 40 * 1024 * 1024;
const MAX_ENTRIES: usize = 500;

pub(super) struct PackageFile {
    pub bytes: Vec<u8>,
    executable: bool,
}

pub(super) type Files = BTreeMap<String, PackageFile>;

/// Downloads at most `limit` bytes.
pub trait Fetch {
    fn fetch(&self, url: &str, limit: u64) -> Result<Vec<u8>, String>;
}

pub struct HttpsFetch;

impl Fetch for HttpsFetch {
    fn fetch(&self, url: &str, limit: u64) -> Result<Vec<u8>, String> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .https_only(true)
            .timeout_global(Some(Duration::from_secs(60)))
            .user_agent("smaller-talk")
            .build()
            .into();
        let failed = |error: ureq::Error| match error {
            ureq::Error::StatusCode(404) => format!(
                "Not found: {url}. The latest public release needs {ARCHIVE_ASSET}, its .minisig and {KEY_ASSET}."
            ),
            ureq::Error::BodyExceedsLimit(_) => format!("The download is too large: {url}"),
            error => format!("Download failed: {error}"),
        };
        agent
            .get(url)
            .call()
            .map_err(failed)?
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(failed)
    }
}

/// The key id minisign prints, for comparing with what the author publishes.
pub fn fingerprint(key: &str) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(key)
        .ok()
        .and_then(|bytes| bytes.get(2..10).map(<[u8]>::to_vec))
        .map(|id| id.iter().rev().map(|b| format!("{b:02X}")).collect())
        .unwrap_or_default()
}

/// Verify the latest release against `pinned`, or against the key it publishes on first use.
pub(super) fn download(
    owner: &str,
    repo: &str,
    pinned: Option<&str>,
    fetch: &dyn Fetch,
) -> Result<(Files, String), String> {
    let asset = |name: &str, limit| {
        fetch.fetch(
            &format!("https://github.com/{owner}/{repo}/releases/latest/download/{name}"),
            limit,
        )
    };
    let text = |bytes| String::from_utf8(bytes).map_err(|_| "The release is not signed correctly.");
    let key = match pinned {
        Some(key) => key.to_owned(),
        None => text(asset(KEY_ASSET, MAX_TEXT)?)?
            .lines()
            .map(str::trim)
            .rfind(|line| !line.is_empty())
            .unwrap_or_default()
            .to_owned(),
    };
    let archive = asset(ARCHIVE_ASSET, MAX_ARCHIVE)?;
    let signature = text(asset(SIGNATURE_ASSET, MAX_TEXT)?)?;
    let invalid = || {
        if pinned.is_some() {
            "The signature does not match the key pinned for this repository. Nothing was changed."
        } else {
            "The signature does not verify. Nothing was installed."
        }
        .to_owned()
    };
    let public = PublicKey::from_base64(&key).map_err(|_| invalid())?;
    let signature = Signature::decode(&signature).map_err(|_| invalid())?;
    public
        .verify(&archive, &signature, false)
        .map_err(|_| invalid())?;
    Ok((extract(&archive)?, key))
}

/// Read a tar.gz into memory. Links, special files and paths that leave the package are refused.
fn extract(archive: &[u8]) -> Result<Files, String> {
    let bad = |error: std::io::Error| format!("The archive could not be read: {error}");
    // Bounds what a small archive can expand into, headers included.
    let reader = flate2::read::GzDecoder::new(archive).take(MAX_TOTAL + 4 * 1024 * 1024);
    let mut tar = tar::Archive::new(reader);
    let mut files = Files::new();
    let (mut entries, mut total) = (0, 0u64);
    for entry in tar.entries().map_err(bad)? {
        let mut entry = entry.map_err(bad)?;
        entries += 1;
        if entries > MAX_ENTRIES {
            return Err("The archive has too many entries.".into());
        }
        let kind = entry.header().entry_type();
        if kind.is_pax_global_extensions() {
            continue;
        }
        let path = entry.path().map_err(bad)?.into_owned();
        let mut parts = Vec::new();
        for component in path.components() {
            match component {
                Component::CurDir => {}
                Component::Normal(part) => {
                    parts.push(part.to_str().ok_or("The archive has a non-UTF-8 path.")?);
                }
                _ => return Err("The archive has a path outside the package.".into()),
            }
        }
        if kind.is_dir() {
            continue;
        }
        if !kind.is_file() {
            return Err("The archive has a link or special file.".into());
        }
        let name = parts.join("/");
        total += entry.size();
        if !is_contained(&name) || entry.size() > MAX_FILE || total > MAX_TOTAL {
            return Err("The archive is too large or has an unusable path.".into());
        }
        let executable = entry.header().mode().map_err(bad)? & 0o111 != 0;
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).map_err(bad)?;
        if bytes.len() as u64 != entry.size()
            || files
                .insert(name, PackageFile { bytes, executable })
                .is_some()
        {
            return Err("The archive is damaged or repeats a file.".into());
        }
    }
    Ok(files)
}

pub(super) fn read_file(root: &Path, name: &str) -> Result<PackageFile, String> {
    let mut path = root.to_path_buf();
    let mut metadata = None;
    for part in name.split('/') {
        path.push(part);
        let found =
            fs::symlink_metadata(&path).map_err(|_| format!("The package is missing {name}."))?;
        if found.file_type().is_symlink() {
            return Err(format!("{name} is a link. Packages cannot use links."));
        }
        metadata = Some(found);
    }
    let metadata = metadata
        .filter(|m| m.is_file() && m.len() <= MAX_FILE)
        .ok_or_else(|| format!("{name} is not a file of a usable size."))?;
    let mut bytes = Vec::new();
    fs::File::open(&path)
        .and_then(|f| f.take(MAX_FILE).read_to_end(&mut bytes))
        .map_err(|error| format!("Could not read {name}: {error}"))?;
    Ok(PackageFile {
        bytes,
        executable: metadata.permissions().mode() & 0o111 != 0,
    })
}

/// `extension.json` and the files it lists; nothing else in the folder is read.
pub(super) fn read_folder(folder: &Path) -> Result<Files, String> {
    let manifest =
        read_file(folder, super::MANIFEST).map_err(|why| format!("{}: {why}", folder.display()))?;
    let listed = Manifest::parse(&manifest.bytes)?.files;
    let mut files = Files::from([(super::MANIFEST.to_owned(), manifest)]);
    let mut total = 0;
    for name in listed {
        let file = read_file(folder, &name)?;
        total += file.bytes.len() as u64;
        if total > MAX_TOTAL {
            return Err("The package is too large.".into());
        }
        files.insert(name, file);
    }
    Ok(files)
}

pub(super) fn write_file(path: &Path, file: &PackageFile) -> std::io::Result<()> {
    use std::io::Write as _;
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(if file.executable { 0o700 } else { 0o600 })
        .open(path)?
        .write_all(&file.bytes)
}
