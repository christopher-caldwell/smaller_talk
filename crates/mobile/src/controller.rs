//! What the desktop app drives: start, stop, pair and revoke.
use crate::{
    access::{Access, AccessError, Device, system_clock},
    server,
};
use serde::Deserialize;
use smaller_talk_application::{MonitorService, RemoteControl};
use std::{
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};
use uuid::Uuid;

/// `mobile/config.json` in the app's data folder, managed by the app or supplied manually.
#[derive(Clone, Debug, Deserialize, serde::Serialize)]
pub struct Config {
    /// The name the certificate is for and the phone opens.
    pub hostname: String,
    /// The one LAN address to listen on.
    pub address: IpAddr,
    pub port: u16,
    pub certificate: PathBuf,
    pub key: PathBuf,
    #[serde(default)]
    pub(crate) managed: bool,
}

impl Config {
    pub(crate) fn load(dir: &Path) -> Result<Self, StartError> {
        let bytes = std::fs::read(dir.join("config.json"))
            .map_err(|_| StartError::NotSetUp(dir.join("config.json")))?;
        let mut config: Self = serde_json::from_slice(&bytes).map_err(|_| StartError::Config)?;
        if config.address.is_unspecified()
            || config.hostname.is_empty()
            || !config
                .hostname
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
        {
            return Err(StartError::Config);
        }
        config.certificate = dir.join(config.certificate);
        config.key = dir.join(config.key);
        Ok(config)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("Connect to Wi-Fi and enable mobile access again.")]
    Network,
    #[error(
        "Could not prepare the certificate. Check the Mac name, certificate dates and setup files."
    )]
    Setup,
    #[error("Mobile access is not set up. Missing {0}.")]
    NotSetUp(PathBuf),
    #[error("config.json needs a hostname, one LAN address, a port, a certificate and a key.")]
    Config,
    #[error("The certificate or key could not be used.")]
    Certificate,
    #[error(
        "This Mac no longer has the address {0}. Turn mobile access off and on to confirm this network."
    )]
    Address(IpAddr),
    #[error("Could not listen on {0}: {1}")]
    Bind(SocketAddr, std::io::Error),
    #[error(transparent)]
    Access(#[from] AccessError),
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    /// Present while listening.
    pub url: Option<String>,
    pub problem: Option<String>,
    pub code: Option<String>,
    pub pending: Option<String>,
    pub devices: Vec<Device>,
}

#[derive(Default)]
struct Inner {
    server: Option<server::Server>,
    access: Option<Arc<Access>>,
    problem: Option<String>,
}

pub struct Mobile {
    dir: PathBuf,
    monitor: Arc<MonitorService>,
    control: Option<Arc<RemoteControl>>,
    inner: Mutex<Inner>,
}

impl Mobile {
    /// Nothing listens until [`Self::start`].
    pub fn new(dir: PathBuf, monitor: Arc<MonitorService>) -> Self {
        Self {
            dir,
            monitor,
            control: None,
            inner: Default::default(),
        }
    }

    /// Let devices the owner allows change chats. Without this every phone is read-only.
    pub fn with_control(mut self, control: Arc<RemoteControl>) -> Self {
        self.control = Some(control);
        self
    }

    pub fn monitor(&self) -> &MonitorService {
        &self.monitor
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn access(&self) -> Result<Arc<Access>, AccessError> {
        let mut inner = self.lock();
        if let Some(access) = &inner.access {
            return Ok(access.clone());
        }
        std::fs::create_dir_all(&self.dir)?;
        let access = Arc::new(Access::open(self.dir.join("devices.json"), system_clock())?);
        inner.access = Some(access.clone());
        Ok(access)
    }

    pub fn phone_certificate(&self) -> PathBuf {
        self.dir.join("AirDrop/Smaller Talk.cer")
    }

    /// Explicit user action. Startup never silently moves to another address.
    pub async fn enable(&self) -> Result<String, StartError> {
        self.start_inner(true).await
    }

    /// Listen on the configured address, replacing any earlier listener.
    pub async fn start(&self) -> Result<String, StartError> {
        self.start_inner(false).await
    }

    async fn start_inner(&self, explicit: bool) -> Result<String, StartError> {
        self.stop().await;
        let started = async {
            if explicit {
                crate::setup::enable(&self.dir)?;
            }
            let config = Config::load(&self.dir)?;
            if config.managed && !explicit {
                crate::setup::issue(&self.dir, &config.hostname)?;
            }
            server::Server::start(
                config,
                self.access()?,
                self.monitor.clone(),
                self.control
                    .clone()
                    .map(|control| (control, self.dir.clone())),
            )
            .await
        }
        .await;
        let mut inner = self.lock();
        match started {
            Ok(server) => {
                let url = server.url().to_owned();
                inner.server = Some(server);
                inner.problem = None;
                Ok(url)
            }
            Err(error) => {
                inner.problem = Some(error.to_string());
                Err(error)
            }
        }
    }

    /// Close the listener and every connection. Turns on the Mac are untouched.
    pub async fn stop(&self) {
        let server = {
            let mut inner = self.lock();
            if let Some(access) = &inner.access {
                access.close_pairing();
            }
            inner.problem = None;
            inner.server.take()
        };
        if let Some(server) = server {
            server.stop().await;
        }
    }

    pub fn status(&self) -> Status {
        let inner = self.lock();
        let lost = inner.server.as_ref().and_then(server::Server::problem);
        let mut status = Status {
            url: inner
                .server
                .as_ref()
                .filter(|_| lost.is_none())
                .map(|s| s.url().to_owned()),
            problem: lost.or_else(|| inner.problem.clone()),
            ..Default::default()
        };
        if let Some(access) = &inner.access {
            status.code = access.code();
            status.pending = access.pending();
            status.devices = access.devices();
        }
        status
    }

    pub fn open_pairing(&self) {
        if let Ok(access) = self.access() {
            access.open_pairing();
        }
    }

    pub fn cancel_pairing(&self) {
        if let Ok(access) = self.access() {
            access.close_pairing();
        }
    }

    pub fn approve(&self, confirmation: &str) -> Result<(), AccessError> {
        self.access()?.approve(confirmation)
    }

    pub fn approve_remembered(&self, confirmation: &str) -> Result<(), AccessError> {
        self.access()?.approve_for(confirmation, true, false)
    }

    /// Approve the matching phone and explicitly grant it chat control.
    pub fn approve_with_control(&self, confirmation: &str) -> Result<(), AccessError> {
        self.access()?.approve_for(confirmation, false, true)
    }

    pub fn set_control(&self, device: Uuid, control: bool) -> Result<(), AccessError> {
        self.access()?.set_control(device, control)
    }

    pub fn revoke(&self, device: Uuid) -> Result<(), AccessError> {
        self.access()?.revoke(device)
    }
}
