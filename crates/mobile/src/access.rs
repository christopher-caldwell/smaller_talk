//! Pairing and device sessions. No HTTP types: the routes translate.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    net::IpAddr,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::watch;
use uuid::Uuid;

pub const PAIRING_SECONDS: u64 = 120;
pub const SESSION_SECONDS: u64 = 30 * 24 * 60 * 60;
const MAX_DEVICES: usize = 8;
const ATTEMPTS: u32 = 10;
const ATTEMPTS_PER_PEER: u32 = 5;

/// Seconds since the Unix epoch.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(u64::MAX, |d| d.as_secs())
    })
}

#[derive(Debug, thiserror::Error)]
pub enum AccessError {
    #[error("Could not save the paired devices: {0}")]
    Storage(#[from] std::io::Error),
    #[error("The paired device list is damaged. Remove devices.json and pair again.")]
    Damaged,
    #[error("Eight devices are already paired. Remove one first.")]
    Full,
    #[error("No phone is waiting for approval.")]
    NothingPending,
    #[error("That phone is no longer paired.")]
    UnknownDevice,
}

/// Only a hash of the credential is kept.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Device {
    pub id: Uuid,
    verifier: String,
    pub created: u64,
    pub expires: u64,
    #[serde(default)]
    pub remembered: bool,
    /// Allowed on the Mac, separately from pairing. Older pairings stay read-only.
    #[serde(default)]
    pub control: bool,
}

/// What a browser asking about its challenge is told.
#[derive(Debug, Eq, PartialEq)]
pub enum PairOutcome {
    Waiting,
    /// The session credential, returned exactly once.
    Approved(String),
    Gone,
}

struct Challenge {
    verifier: String,
    confirmation: String,
    approved: bool,
    remembered: bool,
    control: bool,
}

struct Window {
    closes: u64,
    /// Empty once a browser has used the code.
    code: Option<String>,
    attempts: u32,
    peers: HashMap<IpAddr, u32>,
    challenge: Option<Challenge>,
}

#[derive(Default)]
struct State {
    window: Option<Window>,
    devices: Vec<Device>,
}

pub struct Access {
    path: PathBuf,
    clock: Clock,
    state: Mutex<State>,
    changes: watch::Sender<u64>,
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    // A host without randomness cannot issue credentials.
    getrandom::fill(&mut bytes).expect("the system random source failed");
    bytes
}

fn secret() -> String {
    random::<32>().iter().map(|b| format!("{b:02x}")).collect()
}

fn digits(count: u32) -> String {
    let n = u64::from_le_bytes(random()) % 10u64.pow(count);
    format!("{n:0width$}", width = count as usize)
}

fn hash(value: &str) -> String {
    Sha256::digest(value.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl Access {
    pub fn open(path: PathBuf, clock: Clock) -> Result<Self, AccessError> {
        let devices = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| AccessError::Damaged)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            path,
            clock,
            state: Mutex::new(State {
                window: None,
                devices,
            }),
            changes: watch::Sender::new(0),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = (self.clock)();
        if state.window.as_ref().is_some_and(|w| w.closes <= now) {
            state.window = None;
        }
        state.devices.retain(|d| d.expires > now);
        state
    }

    fn save(&self, devices: &[Device]) -> Result<(), AccessError> {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let temporary = self.path.with_extension("tmp");
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(&serde_json::to_vec(devices).map_err(std::io::Error::other)?)?;
        file.sync_all()?;
        std::fs::rename(temporary, &self.path)?;
        Ok(())
    }

    fn changed(&self) {
        self.changes.send_modify(|n| *n += 1);
    }

    /// Moves when a device is added or removed.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    /// Open a short window and return the code to type on the phone.
    pub fn open_pairing(&self) -> String {
        let code = digits(8);
        self.lock().window = Some(Window {
            closes: (self.clock)() + PAIRING_SECONDS,
            code: Some(code.clone()),
            attempts: 0,
            peers: HashMap::new(),
            challenge: None,
        });
        code
    }

    pub fn close_pairing(&self) {
        self.lock().window = None;
    }

    /// The code still waiting to be typed.
    pub fn code(&self) -> Option<String> {
        self.lock().window.as_ref()?.code.clone()
    }

    /// The value the waiting phone shows, to compare before approving.
    pub fn pending(&self) -> Option<String> {
        let state = self.lock();
        let challenge = state.window.as_ref()?.challenge.as_ref()?;
        (!challenge.approved).then(|| challenge.confirmation.clone())
    }

    /// Spend the code. Returns the browser's challenge and the confirmation to display.
    /// Every refusal looks the same, so a guess learns nothing.
    pub fn use_code(&self, peer: IpAddr, code: &str) -> Option<(String, String)> {
        let mut state = self.lock();
        let window = state.window.as_mut()?;
        window.code.as_ref()?;
        window.attempts += 1;
        let by_peer = window.peers.entry(peer).or_default();
        *by_peer += 1;
        if *by_peer > ATTEMPTS_PER_PEER {
            return None;
        }
        if window.code.as_deref().map(hash) != Some(hash(code)) {
            if window.attempts >= ATTEMPTS {
                state.window = None;
            }
            return None;
        }
        let (token, confirmation) = (secret(), digits(4));
        window.code = None;
        window.challenge = Some(Challenge {
            verifier: hash(&token),
            confirmation: confirmation.clone(),
            approved: false,
            remembered: false,
            control: false,
        });
        Some((token, confirmation))
    }

    /// The Mac owner approves the browser showing the confirmation value.
    pub fn approve(&self, confirmation: &str) -> Result<(), AccessError> {
        self.approve_for(confirmation, false, false)
    }

    pub(crate) fn approve_for(
        &self,
        confirmation: &str,
        remembered: bool,
        control: bool,
    ) -> Result<(), AccessError> {
        let mut state = self.lock();
        if state.devices.len() >= MAX_DEVICES {
            return Err(AccessError::Full);
        }
        let challenge = state
            .window
            .as_mut()
            .and_then(|w| w.challenge.as_mut())
            .filter(|c| !c.approved && c.confirmation == confirmation)
            .ok_or(AccessError::NothingPending)?;
        challenge.approved = true;
        challenge.remembered = remembered;
        challenge.control = control;
        Ok(())
    }

    /// The browser collects its credential once the Mac has approved it.
    pub fn claim(&self, challenge: &str) -> Result<PairOutcome, AccessError> {
        let mut state = self.lock();
        let Some(pending) = state
            .window
            .as_ref()
            .and_then(|w| w.challenge.as_ref())
            .filter(|c| c.verifier == hash(challenge))
        else {
            return Ok(PairOutcome::Gone);
        };
        if !pending.approved {
            return Ok(PairOutcome::Waiting);
        }
        let token = secret();
        let now = (self.clock)();
        let mut devices = state.devices.clone();
        devices.push(Device {
            id: Uuid::new_v4(),
            verifier: hash(&token),
            created: now,
            expires: now + SESSION_SECONDS,
            remembered: pending.remembered,
            control: pending.control,
        });
        self.save(&devices)?;
        state.devices = devices;
        state.window = None;
        drop(state);
        self.changed();
        Ok(PairOutcome::Approved(token))
    }

    pub fn session(&self, token: &str) -> Option<Uuid> {
        let verifier = hash(token);
        self.lock()
            .devices
            .iter()
            .find(|d| d.verifier == verifier)
            .map(|d| d.id)
    }

    /// Extend only a remembered, still valid device. Limit disk writes to once a day.
    pub(crate) fn refresh(&self, id: Uuid) -> Result<bool, AccessError> {
        let mut state = self.lock();
        let now = (self.clock)();
        let Some(index) = state.devices.iter().position(|d| {
            d.id == id
                && d.remembered
                && d.expires > now
                && d.expires <= now + SESSION_SECONDS - 86400
        }) else {
            return Ok(false);
        };
        let mut devices = state.devices.clone();
        devices[index].expires = now + SESSION_SECONDS;
        self.save(&devices)?;
        state.devices = devices;
        Ok(true)
    }

    /// Grant or withdraw chat control for one paired device. Withdrawal applies at once.
    pub fn set_control(&self, device: Uuid, control: bool) -> Result<(), AccessError> {
        {
            let mut state = self.lock();
            let mut devices = state.devices.clone();
            let found = devices
                .iter_mut()
                .find(|d| d.id == device)
                .ok_or(AccessError::UnknownDevice)?;
            found.control = control;
            let saved = self.save(&devices);
            // Never keep control that could not be saved as withdrawn.
            if saved.is_ok() || !control {
                state.devices = devices;
            }
            saved?;
        }
        self.changed();
        Ok(())
    }

    pub fn has_control(&self, device: Uuid) -> bool {
        self.lock()
            .devices
            .iter()
            .any(|d| d.id == device && d.control)
    }

    /// Still paired and unexpired.
    pub fn is_valid(&self, device: Uuid) -> bool {
        self.lock().devices.iter().any(|d| d.id == device)
    }

    pub fn devices(&self) -> Vec<Device> {
        self.lock().devices.clone()
    }

    /// Takes effect at once, even if saving fails; the error says it may return on restart.
    pub fn revoke(&self, device: Uuid) -> Result<(), AccessError> {
        let devices = {
            let mut state = self.lock();
            state.devices.retain(|d| d.id != device);
            state.devices.clone()
        };
        self.changed();
        self.save(&devices)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn access() -> (Access, Arc<AtomicU64>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let now = Arc::new(AtomicU64::new(1000));
        let time = now.clone();
        let access = Access::open(
            dir.path().join("devices.json"),
            Arc::new(move || time.load(Ordering::Relaxed)),
        )
        .unwrap();
        (access, now, dir)
    }

    const PEER: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

    #[test]
    fn pairing_needs_the_code_and_the_owner_and_each_is_used_once() {
        let (access, now, dir) = access();
        assert_eq!(access.use_code(PEER, "00000000"), None, "no window");
        let code = access.open_pairing();
        let (challenge, confirmation) = access.use_code(PEER, &code).unwrap();
        assert_eq!(access.use_code(PEER, &code), None, "competing browser");
        assert_eq!(access.pending().as_deref(), Some(confirmation.as_str()));
        assert_eq!(access.claim(&challenge).unwrap(), PairOutcome::Waiting);
        assert_eq!(access.claim("forged").unwrap(), PairOutcome::Gone);
        assert!(access.approve("not-it").is_err());
        access.approve(&confirmation).unwrap();
        let PairOutcome::Approved(token) = access.claim(&challenge).unwrap() else {
            panic!("not approved");
        };
        assert_eq!(access.claim(&challenge).unwrap(), PairOutcome::Gone);
        let device = access.session(&token).unwrap();

        let saved = std::fs::read_to_string(dir.path().join("devices.json")).unwrap();
        assert!(!saved.contains(&token), "only a verifier is stored");
        let reopened = Access::open(dir.path().join("devices.json"), access.clock.clone()).unwrap();
        assert_eq!(reopened.session(&token), Some(device));

        now.fetch_add(SESSION_SECONDS, Ordering::Relaxed);
        assert!(access.session(&token).is_none() && !access.is_valid(device));
    }

    #[test]
    fn remembered_phones_renew_on_use_but_never_after_expiry_or_revocation() {
        let (access, now, dir) = access();
        let pair = |remember| {
            let code = access.open_pairing();
            let (challenge, shown) = access.use_code(PEER, &code).unwrap();
            access.approve_for(&shown, remember, false).unwrap();
            assert!(access.approve_for(&shown, !remember, false).is_err());
            let PairOutcome::Approved(token) = access.claim(&challenge).unwrap() else {
                panic!()
            };
            (access.session(&token).unwrap(), token)
        };
        let (fixed, _) = pair(false);
        let (id, token) = pair(true);
        let (removed, _) = pair(true);
        access.revoke(removed).unwrap();
        now.fetch_add(29 * 86400, Ordering::Relaxed);
        assert!(!access.refresh(fixed).unwrap());
        assert!(!access.refresh(removed).unwrap());
        assert!(access.refresh(id).unwrap());
        assert!(!access.refresh(id).unwrap());
        now.fetch_add(86400, Ordering::Relaxed);
        let reopened = Access::open(dir.path().join("devices.json"), access.clock.clone()).unwrap();
        assert!(!reopened.is_valid(fixed));
        assert_eq!(reopened.session(&token), Some(id));
        now.fetch_add(SESSION_SECONDS, Ordering::Relaxed);
        assert!(!reopened.refresh(id).unwrap());
        assert!(!reopened.is_valid(id));
    }

    #[test]
    fn windows_expire_guesses_are_limited_and_revocation_is_immediate() {
        let (access, now, _dir) = access();
        let code = access.open_pairing();
        now.fetch_add(PAIRING_SECONDS, Ordering::Relaxed);
        assert_eq!(access.use_code(PEER, &code), None, "expired");

        let code = access.open_pairing();
        for _ in 0..ATTEMPTS_PER_PEER {
            assert_eq!(access.use_code(PEER, "x"), None);
        }
        assert_eq!(access.use_code(PEER, &code), None, "this peer is spent");
        for n in 0..ATTEMPTS {
            access.use_code(IpAddr::from([10, 0, 0, n as u8]), "x");
        }
        assert_eq!(access.code(), None, "the window closes");

        let code = access.open_pairing();
        let (challenge, confirmation) = access.use_code(PEER, &code).unwrap();
        access.approve(&confirmation).unwrap();
        let PairOutcome::Approved(token) = access.claim(&challenge).unwrap() else {
            panic!("not approved");
        };
        let mut changes = access.subscribe();
        changes.borrow_and_update();
        access.revoke(access.session(&token).unwrap()).unwrap();
        assert!(changes.has_changed().unwrap() && access.session(&token).is_none());
    }
}
