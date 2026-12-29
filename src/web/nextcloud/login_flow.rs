//! Pending Login Flow v2 logins (ADR 0017): an in-memory map with a TTL and
//! a size bound — a restart only cancels a login in progress. A flow is
//! keyed by its *login* token (in the browser URL); the app polls with a
//! separate *poll* token, stored only as its SHA-256 and compared in
//! constant time. A flow moves `Started` → `Authenticated` (the browser
//! step proved who the user is) → `Granted` (the user confirmed the
//! device); the poll that sees `Granted` removes it (single use). Every
//! browser form carries the flow's nonce, rotated at each step, so only the
//! browser that passed the previous step can take the next one.

use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use uuid::Uuid;

/// How long a started login stays usable.
pub const TTL: Duration = Duration::from_secs(20 * 60);
/// Most logins pending at once. A new one evicts the oldest flow still
/// `Started`; only when every slot is past the browser step is it refused.
pub const CAPACITY: usize = 256;
/// Most `Started` flows per client network ([`origin_key`]); a new one
/// evicts that network's oldest, so a few clients cannot fill the store.
pub const PER_ORIGIN: usize = 3;
/// Most flows past the browser step per user; signing in another evicts
/// that user's oldest, so one account cannot fill the store with flows that
/// are never evicted otherwise.
pub const PER_USER: usize = 3;

/// Where a flow is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage {
    Started,
    Authenticated { user_id: Uuid, username: String },
    Granted { user_id: Uuid },
}

impl Stage {
    /// The user a flow past the browser step belongs to.
    fn user_id(&self) -> Option<Uuid> {
        match self {
            Stage::Started => None,
            Stage::Authenticated { user_id, .. } | Stage::Granted { user_id } => Some(*user_id),
        }
    }
}

/// What the browser page shows of a flow.
#[derive(Debug, Clone)]
pub struct FlowView {
    pub device: String,
    /// The IP address the flow was started from, if known.
    pub origin: Option<String>,
    /// How long ago the flow was started.
    pub age: Duration,
    pub nonce: String,
    pub stage: Stage,
}

/// The result of a poll.
#[derive(Debug, PartialEq, Eq)]
pub enum Poll {
    /// Unknown, expired, or not granted yet (Nextcloud answers 404 for all).
    NotReady,
    /// Granted: issue the app password now. The flow is gone.
    Granted { user_id: Uuid, device: String },
}

/// A refused flow step.
#[derive(Debug, PartialEq, Eq)]
pub enum FlowError {
    /// Unknown or expired login token.
    Gone,
    /// Wrong nonce or a step out of order.
    Invalid,
    /// [`CAPACITY`] logins are pending, all past the browser step.
    Full,
}

struct Pending {
    poll_hash: [u8; 32],
    device: String,
    origin: Option<String>,
    created: Instant,
    nonce: String,
    stage: Stage,
}

/// The pending logins.
pub struct LoginFlows {
    inner: Mutex<HashMap<String, Pending>>,
    ttl: Duration,
    capacity: usize,
}

/// The process-wide store.
pub fn flows() -> &'static LoginFlows {
    static FLOWS: OnceLock<LoginFlows> = OnceLock::new();
    FLOWS.get_or_init(|| LoginFlows::new(TTL, CAPACITY))
}

fn sha256(s: &str) -> [u8; 32] {
    Sha256::digest(s.as_bytes()).into()
}

fn token() -> Result<SecretString, FlowError> {
    crate::auth::app_password::generate_with_prefix("").map_err(|_| FlowError::Invalid)
}

impl LoginFlows {
    pub fn new(ttl: Duration, capacity: usize) -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
            ttl,
            capacity,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Pending>> {
        // A panic mid-update leaves at worst one odd flow, which expires.
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let ttl = self.ttl;
        map.retain(|_, p| p.created.elapsed() < ttl);
        map
    }

    /// Start a flow for `device`, requested from the IP address `origin`:
    /// `(login token, poll token)`.
    pub fn start(
        &self,
        device: String,
        origin: Option<String>,
    ) -> Result<(String, SecretString), FlowError> {
        let login = token()?.expose_secret().to_string();
        let poll = token()?;
        let nonce = token()?.expose_secret().to_string();
        let mut map = self.lock();
        let key = origin.as_deref().map(origin_key);
        let same_origin = |p: &Pending| key.is_some() && p.origin.as_deref().map(origin_key) == key;
        // Evicting that network's oldest makes room for this one.
        let evicted_own = oldest_started(&map, same_origin, PER_ORIGIN)
            .and_then(|l| map.remove(&l))
            .is_some();
        if !evicted_own && map.len() >= self.capacity {
            let evict = oldest_started(&map, |_| true, 1).ok_or(FlowError::Full)?;
            map.remove(&evict);
        }
        map.insert(
            login.clone(),
            Pending {
                poll_hash: sha256(poll.expose_secret()),
                device,
                origin,
                created: Instant::now(),
                nonce,
                stage: Stage::Started,
            },
        );
        Ok((login, poll))
    }

    pub fn view(&self, login: &str) -> Option<FlowView> {
        self.lock().get(login).map(|p| FlowView {
            device: p.device.clone(),
            origin: p.origin.clone(),
            age: p.created.elapsed(),
            nonce: p.nonce.clone(),
            stage: p.stage.clone(),
        })
    }

    /// Run `step` on the flow when `nonce` is its current one; the nonce is
    /// rotated after a successful step.
    fn step(
        &self,
        login: &str,
        nonce: &str,
        step: impl FnOnce(&mut Pending) -> Result<(), FlowError>,
    ) -> Result<String, FlowError> {
        let fresh = token()?.expose_secret().to_string();
        let mut map = self.lock();
        let pending = map.get_mut(login).ok_or(FlowError::Gone)?;
        if !bool::from(pending.nonce.as_bytes().ct_eq(nonce.as_bytes())) {
            return Err(FlowError::Invalid);
        }
        step(pending)?;
        pending.nonce = fresh.clone();
        Ok(fresh)
    }

    /// Whether `nonce` is the flow's current one (checked before the
    /// browser step spends a password verification).
    pub fn nonce_ok(&self, login: &str, nonce: &str) -> bool {
        self.lock()
            .get(login)
            .is_some_and(|p| bool::from(p.nonce.as_bytes().ct_eq(nonce.as_bytes())))
    }

    /// The browser step identified the user; returns the next nonce.
    pub fn authenticate(
        &self,
        login: &str,
        nonce: &str,
        user_id: Uuid,
        username: String,
    ) -> Result<String, FlowError> {
        let next = self.step(login, nonce, |p| match p.stage {
            Stage::Started => {
                p.stage = Stage::Authenticated { user_id, username };
                Ok(())
            }
            _ => Err(FlowError::Invalid),
        })?;
        let mut map = self.lock();
        let mut own: Vec<_> = map
            .iter()
            .filter(|(l, p)| *l != login && p.stage.user_id() == Some(user_id))
            .map(|(l, p)| (p.created, l.clone()))
            .collect();
        own.sort();
        let excess = (own.len() + 1).saturating_sub(PER_USER);
        for (_, l) in own.into_iter().take(excess) {
            map.remove(&l);
        }
        Ok(next)
    }

    /// The user confirmed the device.
    pub fn grant(&self, login: &str, nonce: &str) -> Result<(), FlowError> {
        self.step(login, nonce, |p| match p.stage {
            Stage::Authenticated { user_id, .. } => {
                p.stage = Stage::Granted { user_id };
                Ok(())
            }
            _ => Err(FlowError::Invalid),
        })
        .map(drop)
    }

    /// The user declined: the flow is dropped.
    pub fn cancel(&self, login: &str, nonce: &str) -> Result<(), FlowError> {
        self.step(login, nonce, |_| Ok(()))?;
        self.lock().remove(login);
        Ok(())
    }

    /// The app polls with its poll token. Every pending flow is compared in
    /// constant time (at most [`CAPACITY`]).
    pub fn poll(&self, poll_token: &str) -> Poll {
        let hash = sha256(poll_token);
        let mut map = self.lock();
        let mut found = None;
        for (login, p) in map.iter() {
            if bool::from(p.poll_hash.ct_eq(&hash)) {
                found = Some(login.clone());
            }
        }
        let Some(login) = found else {
            return Poll::NotReady;
        };
        match map.get(&login).map(|p| p.stage.clone()) {
            Some(Stage::Granted { user_id }) => {
                let device = map.remove(&login).map(|p| p.device).unwrap_or_default();
                Poll::Granted { user_id, device }
            }
            _ => Poll::NotReady,
        }
    }
}

/// The login token of the oldest `Started` flow matching `filter`, when at
/// least `at_least` of them are pending.
fn oldest_started(
    map: &HashMap<String, Pending>,
    filter: impl Fn(&Pending) -> bool,
    at_least: usize,
) -> Option<String> {
    let started: Vec<_> = map
        .iter()
        .filter(|(_, p)| p.stage == Stage::Started && filter(p))
        .collect();
    if started.len() < at_least {
        return None;
    }
    started
        .into_iter()
        .min_by_key(|(_, p)| p.created)
        .map(|(login, _)| login.clone())
}

/// The client network an address belongs to: an IPv4 address itself, an
/// IPv6 address its /64 (one host usually holds the whole prefix).
pub fn origin_key(ip: &str) -> String {
    match ip.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(v6)) => {
            let s = v6.segments();
            format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
        _ => ip.to_string(),
    }
}

/// A flow's age as the confirm page says it: "just now", "1 minute ago",
/// "5 minutes ago".
pub fn ago(age: Duration) -> String {
    match age.as_secs() / 60 {
        0 => "just now".to_string(),
        1 => "1 minute ago".to_string(),
        n => format!("{n} minutes ago"),
    }
}

/// The app password name for a client: its `User-Agent`, control
/// characters dropped, whitespace collapsed, at most 100 characters.
pub fn device_name(user_agent: Option<&str>) -> String {
    let cleaned: String = user_agent
        .unwrap_or_default()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let name: String = cleaned.chars().take(100).collect();
    if name.is_empty() {
        "Nextcloud client".to_string()
    } else {
        name
    }
}

#[cfg(test)]
#[path = "login_flow_tests.rs"]
mod tests;
