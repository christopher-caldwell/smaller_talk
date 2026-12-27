//! Local certificate setup for the Mac's Wi-Fi interface. Manual configs stay untouched.
use crate::{Config, StartError};
use std::{fs, net::Ipv4Addr, path::Path, process::Command};

fn read(program: &str, args: &[&str]) -> Result<String, StartError> {
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|_| StartError::Network)?;
    let value = String::from_utf8_lossy(&output.stdout);
    let value = value.trim();
    if !output.status.success() || value.is_empty() {
        return Err(StartError::Network);
    }
    Ok(value.to_owned())
}

#[cfg(target_os = "macos")]
fn wifi_device() -> Option<String> {
    // SAFETY: The shared client and its retained interface stay within this call.
    objc2::rc::autoreleasepool(|_| unsafe {
        let client = objc2_core_wlan::CWWiFiClient::sharedWiFiClient();
        Some(client.interface()?.interfaceName()?.to_string())
    })
}

#[cfg(not(target_os = "macos"))]
fn wifi_device() -> Option<String> {
    None
}

/// Only an explicit enable may select a new network address.
pub(crate) fn enable(dir: &Path) -> Result<(), StartError> {
    let path = dir.join("config.json");
    if path.try_exists().map_err(|_| StartError::Config)? && !Config::load(dir)?.managed {
        return Ok(());
    }
    let name = read("/usr/sbin/scutil", &["--get", "LocalHostName"])?.to_lowercase();
    let device = wifi_device().ok_or(StartError::Network)?;
    let ip = read("/usr/sbin/ipconfig", &["getifaddr", &device])?
        .parse::<Ipv4Addr>()
        .map_err(|_| StartError::Network)?;
    configure(dir, &format!("{name}.local"), ip)
}

fn configure(dir: &Path, hostname: &str, ip: Ipv4Addr) -> Result<(), StartError> {
    let config = Config {
        hostname: hostname.to_owned(),
        address: ip.into(),
        port: 8443,
        certificate: "cert.pem".into(),
        key: "key.pem".into(),
        managed: true,
    };
    issue(dir, hostname)?;
    let temp = dir.join("config.json.new");
    fs::write(
        &temp,
        serde_json::to_vec_pretty(&config).map_err(|_| StartError::Config)?,
    )
    .and_then(|()| fs::rename(temp, dir.join("config.json")))
    .map_err(|_| StartError::Config)
}

pub(crate) fn issue(dir: &Path, hostname: &str) -> Result<(), StartError> {
    let ca = dir.join("authority");
    if dir.join("config.json").exists() && !ca.join("root.pem").is_file() {
        return Err(StartError::Setup);
    }
    let result = Command::new("/bin/sh")
        .args([
            "-c",
            include_str!("../../../scripts/mobile_certificate.sh"),
            "mobile-certificate",
        ])
        .arg(&ca)
        .arg(dir)
        .arg(hostname)
        .output()
        .map_err(|_| StartError::Setup)?;
    if !result.status.success() {
        return Err(StartError::Setup);
    }
    // Finder opens a folder with just the public certificate.
    let share = dir.join("AirDrop");
    let public = share.join("Smaller Talk.cer");
    let root = fs::read(ca.join("root.cer")).map_err(|_| StartError::Setup)?;
    if fs::read(&public).ok().as_ref() != Some(&root) {
        fs::create_dir_all(&share)
            .and_then(|()| fs::write(public, root))
            .map_err(|_| StartError::Setup)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reissuing_preserves_phone_trust_and_refuses_a_different_host() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("app data/mobile");
        configure(&dir, "test.local", Ipv4Addr::LOCALHOST).unwrap();
        let cert = dir.join("AirDrop/Smaller Talk.cer");
        let original = fs::read(&cert).unwrap();
        let config = Config::load(&dir).unwrap();
        assert!(config.managed);
        let leaf = fs::read(&config.certificate).unwrap();
        issue(&dir, "test.local").unwrap();
        assert_eq!(leaf, fs::read(&config.certificate).unwrap());
        fs::remove_file(&config.certificate).unwrap();
        issue(&dir, "test.local").unwrap();
        assert_ne!(leaf, fs::read(&config.certificate).unwrap());
        assert_eq!(original, fs::read(&cert).unwrap());
        assert!(issue(&dir, "another.local").is_err());
        assert_eq!(fs::read_dir(dir.join("AirDrop")).unwrap().count(), 1);
    }
}
