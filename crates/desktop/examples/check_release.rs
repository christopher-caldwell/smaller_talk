//! Exercise the desktop update feed without installing or opening the app.
use anyhow::{Context, Result, ensure};
use gpui_updater_core::{
    EngineConfig, GitHubSource, UpdateEngine, Verification, Version, VersionBinding,
};

fn main() -> Result<()> {
    let previous = std::env::args()
        .nth(1)
        .context("expected previous version")?;
    let config = EngineConfig::new(Version::parse(&previous)?)
        .minisign_public_key(smaller_talk_speech::RELEASE_KEY.trim())
        .verification(Verification::Signature)
        .version_binding(VersionBinding::Required)
        .max_download_size(256 * 1024 * 1024);
    let engine = UpdateEngine::new(
        GitHubSource::new("christopher-caldwell", "smaller_talk")
            .asset_contains("-macos-arm64.dmg")
            .with_minisig(),
        config,
    );
    let release = engine.check()?.context("no update found")?;
    println!("{previous} found {}", release.version);
    ensure!(
        release.version == Version::parse(env!("CARGO_PKG_VERSION"))?,
        "unexpected update version"
    );
    Ok(())
}
