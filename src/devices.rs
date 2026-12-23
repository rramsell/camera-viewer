//! Signed-in devices, persisted so sign-ins survive restarts.
//!
//! Browsers hold a random token in a cookie; only its SHA-256 hash is stored.
//! Trusted devices stay signed in (their expiry slides forward on use) and are
//! written to disk. Untrusted sign-ins expire after 12 hours and live in memory.
//!
//! The file also holds a salted, slow hash of the web password. When the password
//! changes, the hash no longer matches and every device has to sign in again.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ring::pbkdf2;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::files::Writer;
use crate::limit::Limiter;

/// Browsers cap cookie lifetimes at 400 days.
pub const TRUSTED_SECS: u64 = 400 * 24 * 3600;
const SESSION_SECS: u64 = 12 * 3600;
/// How long the web password is good for changes that need it.
const PROVED_SECS: u64 = 600;
const TOUCH_INTERVAL_SECS: u64 = 600;
/// How often an open stream checks whether its sign-in has expired.
const EXPIRY_CHECK: Duration = Duration::from_secs(30);
/// Computed only at start-up, so it can afford to be slow. Tests start up often.
const PBKDF2_ROUNDS: NonZeroU32 = NonZeroU32::new(if cfg!(test) { 10 } else { 600_000 }).unwrap();

#[derive(Serialize, Deserialize, Clone)]
pub struct Device {
    pub label: String,
    pub created: u64,
    pub last_seen: u64,
    pub expires: u64,
    pub trusted: bool,
    /// When the web password was last entered on it. Forgotten at a restart.
    #[serde(skip)]
    proved: Option<u64>,
    /// Its own allowance of wrong passwords, so that nobody else can use it up. It goes
    /// when the device does, so there are never more of them than devices.
    #[serde(skip, default = "guesses")]
    guesses: Arc<Limiter>,
}

fn guesses() -> Arc<Limiter> {
    Arc::new(Limiter::for_passwords())
}

/// The saved file.
#[derive(Serialize, Deserialize)]
struct Store<K: Eq + std::hash::Hash, D> {
    password: PasswordHash,
    devices: HashMap<K, D>,
}

#[derive(Serialize, Deserialize, Clone)]
struct PasswordHash {
    salt: String,
    hash: String,
}

impl PasswordHash {
    fn new(password: &str) -> Self {
        let mut salt = [0u8; 16];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut salt)
            .expect("the operating system's random number generator is available");
        Self::with_salt(password, hex(&salt))
    }

    fn with_salt(password: &str, salt: String) -> Self {
        let mut out = [0u8; 32];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            PBKDF2_ROUNDS,
            salt.as_bytes(),
            password.as_bytes(),
            &mut out,
        );
        PasswordHash {
            salt,
            hash: hex(&out),
        }
    }

    fn matches(&self, password: &str) -> bool {
        Self::with_salt(password, self.salt.clone()).hash == self.hash
    }
}

pub struct Devices {
    password: PasswordHash,
    by_hash: Mutex<HashMap<String, Device>>,
    writer: Writer,
    /// Signalled whenever a device is signed out, so open streams can re-check.
    removed: watch::Sender<()>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Lower-case hexadecimal, two digits per byte.
pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn hash(token: &str) -> String {
    hex(ring::digest::digest(&ring::digest::SHA256, token.as_bytes()).as_ref())
}

/// The public id of the device that holds this token.
pub fn id_of(token: &str) -> String {
    public_id(&hash(token))
}

fn public_id(hash: &str) -> String {
    hash.chars().take(12).collect()
}

impl Devices {
    pub fn load(path: &str, password: &str) -> Self {
        Self::load_at(path, password, now())
    }

    fn load_at(path: &str, password: &str, t: u64) -> Self {
        let store: Option<Store<String, Device>> = std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok());
        let (password, mut map) = match store {
            Some(s) if s.password.matches(password) => (s.password, s.devices),
            Some(_) => {
                eprintln!("the web password has changed; every device must sign in again");
                (PasswordHash::new(password), HashMap::new())
            }
            None => (PasswordHash::new(password), HashMap::new()),
        };
        map.retain(|_, d| d.expires > t);
        let devices = Devices {
            password,
            by_hash: Mutex::new(map),
            writer: Writer::start(path.to_string(), "signed-in devices"),
            removed: watch::Sender::new(()),
        };
        devices.save(&devices.by_hash.lock().unwrap());
        devices
    }

    /// Queues the trusted devices for writing. Callers hold the map's lock, so
    /// saves reach the writer in the order the changes were made.
    fn save(&self, map: &HashMap<String, Device>) {
        let store = Store {
            password: self.password.clone(),
            devices: map.iter().filter(|(_, d)| d.trusted).collect(),
        };
        if let Ok(json) = serde_json::to_string_pretty(&store) {
            self.writer.submit(json);
        }
    }

    /// Waits until all changes so far are saved.
    pub fn flush(&self) {
        self.writer.flush();
    }

    /// The same, and whether it worked. If not, a device that was signed out stays so
    /// only until the program starts again.
    pub async fn saved(&self) -> bool {
        self.writer.saved().await
    }

    pub fn add(&self, token: &str, label: String, trusted: bool) {
        self.add_at(token, label, trusted, now());
    }

    fn add_at(&self, token: &str, label: String, trusted: bool, t: u64) {
        let device = Device {
            label,
            created: t,
            last_seen: t,
            expires: t + if trusted { TRUSTED_SECS } else { SESSION_SECS },
            trusted,
            proved: Some(t),
            guesses: guesses(),
        };
        let mut map = self.by_hash.lock().unwrap();
        map.insert(hash(token), device);
        self.save(&map);
    }

    pub fn check(&self, token: &str) -> Option<Device> {
        self.check_at(token, now())
    }

    fn check_at(&self, token: &str, t: u64) -> Option<Device> {
        let key = hash(token);
        let mut map = self.by_hash.lock().unwrap();
        let device = map.get_mut(&key)?;

        if device.expires <= t {
            map.remove(&key);
            self.save(&map);
            return None;
        }
        if t.saturating_sub(device.last_seen) < TOUCH_INTERVAL_SECS {
            return Some(device.clone());
        }

        device.last_seen = t;
        if device.trusted {
            device.expires = t + TRUSTED_SECS;
        }
        let device = device.clone();
        self.save(&map);
        Some(device)
    }

    /// The device's allowance of wrong passwords.
    pub fn guesses(&self, token: &str) -> Option<Arc<Limiter>> {
        let map = self.by_hash.lock().unwrap();
        map.get(&hash(token)).map(|d| d.guesses.clone())
    }

    /// Notes that the web password was just entered on this device.
    pub fn prove(&self, token: &str) {
        self.prove_at(token, now());
    }

    fn prove_at(&self, token: &str, t: u64) {
        if let Some(device) = self.by_hash.lock().unwrap().get_mut(&hash(token)) {
            device.proved = Some(t);
        }
    }

    /// Whether the web password was entered on this device a short while ago.
    pub fn proved(&self, token: &str) -> bool {
        self.proved_at(token, now())
    }

    fn proved_at(&self, token: &str, t: u64) -> bool {
        let map = self.by_hash.lock().unwrap();
        let at = map.get(&hash(token)).and_then(|d| d.proved);
        // A clock that was set back counts as a long time.
        at.and_then(|at| t.checked_sub(at))
            .is_some_and(|ago| ago < PROVED_SECS)
    }

    /// As if ten minutes had passed.
    #[cfg(test)]
    pub fn forget_proofs(&self) {
        for device in self.by_hash.lock().unwrap().values_mut() {
            device.proved = None;
        }
    }

    /// Completes once `token` is signed out or expires. Unlike `check`, this does
    /// not count as use, so an open stream does not extend the sign-in.
    pub async fn signed_out(&self, token: &str) {
        let key = hash(token);
        let mut removed = self.removed.subscribe();
        loop {
            let active = self
                .by_hash
                .lock()
                .unwrap()
                .get(&key)
                .is_some_and(|d| d.expires > now());
            if !active {
                return;
            }
            // Removals wake this at once; the timeout catches expiry.
            let _ = tokio::time::timeout(EXPIRY_CHECK, removed.changed()).await;
        }
    }

    /// Returns whether it was signed in.
    pub fn remove_token(&self, token: &str) -> bool {
        let mut map = self.by_hash.lock().unwrap();
        let found = map.remove(&hash(token)).is_some();
        if found {
            self.save(&map);
            self.removed.send_replace(());
        }
        found
    }

    pub fn remove_id(&self, id: &str) {
        let mut map = self.by_hash.lock().unwrap();
        let before = map.len();
        map.retain(|h, _| public_id(h) != id);
        if map.len() != before {
            self.save(&map);
            self.removed.send_replace(());
        }
    }

    pub fn remove_others(&self, token: &str) {
        let keep = hash(token);
        let mut map = self.by_hash.lock().unwrap();
        map.retain(|h, _| *h == keep);
        self.save(&map);
        self.removed.send_replace(());
    }

    /// Returns `(public id, device, is current device)`, most recently used first.
    pub fn list(&self, current_token: Option<&str>) -> Vec<(String, Device, bool)> {
        self.list_at(current_token, now())
    }

    fn list_at(&self, current_token: Option<&str>, t: u64) -> Vec<(String, Device, bool)> {
        let current = current_token.map(hash);
        let map = self.by_hash.lock().unwrap();
        let mut list: Vec<_> = map
            .iter()
            .filter(|(_, d)| d.expires > t)
            .map(|(h, d)| (public_id(h), d.clone(), Some(h) == current.as_ref()))
            .collect();
        list.sort_by_key(|entry| std::cmp::Reverse(entry.1.last_seen));
        list
    }
}

impl Drop for Devices {
    fn drop(&mut self) {
        self.flush();
    }
}

/// A short description such as "Chrome on Android".
pub fn label_from_user_agent(ua: &str) -> String {
    let os = [
        ("iPhone", "iPhone"),
        ("iPad", "iPad"),
        ("Android", "Android"),
        ("Windows", "Windows"),
        ("Macintosh", "Mac"),
        ("Linux", "Linux"),
    ]
    .iter()
    .find(|(needle, _)| ua.contains(needle))
    .map_or("unknown device", |(_, name)| name);

    let browser = [
        ("Edg/", "Edge"),
        ("SamsungBrowser", "Samsung Internet"),
        ("Firefox/", "Firefox"),
        ("FxiOS", "Firefox"),
        ("CriOS", "Chrome"),
        ("Chrome/", "Chrome"),
        ("Safari/", "Safari"),
    ]
    .iter()
    .find(|(needle, _)| ua.contains(needle))
    .map_or("Browser", |(_, name)| name);

    format!("{browser} on {os}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: u64 = 1_700_000_000;

    struct TempStore(String);

    impl TempStore {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("cv-devices-{}-{name}.json", std::process::id()));
            let _ = std::fs::remove_file(&path);
            TempStore(path.to_str().unwrap().to_string())
        }
        fn open(&self, t: u64) -> Devices {
            Devices::load_at(&self.0, "pw", t)
        }
        fn saved(&self, devices: &Devices) -> HashMap<String, Device> {
            devices.flush();
            let text = std::fs::read_to_string(&self.0).unwrap();
            let store: Store<String, Device> = serde_json::from_str(&text).unwrap();
            store.devices
        }
    }

    impl Drop for TempStore {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
            let _ = std::fs::remove_file(format!("{}.tmp", self.0));
        }
    }

    #[test]
    fn untrusted_sign_in_lasts_12_hours_and_is_not_saved() {
        let store = TempStore::new("untrusted");
        let d = store.open(T0);
        d.add_at("tok", "Chrome on Android".into(), false, T0);
        assert!(store.saved(&d).is_empty());

        let seen = d.check_at("tok", T0 + SESSION_SECS - 1).unwrap();
        assert_eq!(
            seen.expires,
            T0 + SESSION_SECS,
            "untrusted expiry never slides"
        );
        assert_eq!(seen.last_seen, T0 + SESSION_SECS - 1);
        assert!(d.check_at("tok", T0 + SESSION_SECS).is_none());
        assert!(d.list_at(None, T0).is_empty(), "expired entry is removed");
        d.flush();
        assert!(
            store.open(T0).check_at("tok", T0).is_none(),
            "not kept across restarts"
        );
    }

    #[test]
    fn trusted_device_survives_restart() {
        let store = TempStore::new("trusted");
        let d = store.open(T0);
        d.add_at("tok", "Safari on iPhone".into(), true, T0);
        assert_eq!(store.saved(&d).len(), 1);
        let saved_key = store.saved(&d).into_keys().next().unwrap();
        drop(d);
        assert_eq!(
            saved_key.len(),
            64,
            "only the SHA-256 hex of the token is stored"
        );
        assert!(!saved_key.contains("tok"));

        let device = store.open(T0 + 5).check_at("tok", T0 + 5).unwrap();
        assert_eq!(device.label, "Safari on iPhone");
        assert!(device.trusted);
    }

    #[test]
    fn changing_the_password_signs_everyone_out() {
        let store = TempStore::new("password");
        let d = store.open(T0);
        d.add_at("tok", "x".into(), true, T0);
        drop(d);
        let text = std::fs::read_to_string(&store.0).unwrap();
        assert!(
            !text.contains("\"pw\""),
            "the password itself is not stored"
        );
        assert!(store.open(T0).check_at("tok", T0).is_some());

        let changed = Devices::load_at(&store.0, "new", T0);
        assert!(changed.check_at("tok", T0).is_none());
        drop(changed);
        assert!(
            store.open(T0).check_at("tok", T0).is_none(),
            "changing it back does not restore old sign-ins"
        );
    }

    #[test]
    fn trusted_expiry_slides_after_touch_interval() {
        let store = TempStore::new("sliding");
        let d = store.open(T0);
        d.add_at("tok", "x".into(), true, T0);

        let quick = d.check_at("tok", T0 + TOUCH_INTERVAL_SECS - 1).unwrap();
        assert_eq!(quick.last_seen, T0);
        assert_eq!(quick.expires, T0 + TRUSTED_SECS);

        let later = T0 + TOUCH_INTERVAL_SECS;
        let touched = d.check_at("tok", later).unwrap();
        assert_eq!(touched.last_seen, later);
        assert_eq!(touched.expires, later + TRUSTED_SECS);
        assert_eq!(
            store.saved(&d).values().next().unwrap().expires,
            later + TRUSTED_SECS
        );

        // Used just before expiry, it keeps going; unused, it lapses.
        let near_end = later + TRUSTED_SECS - 1;
        assert!(d.check_at("tok", near_end).is_some());
        assert!(d.check_at("tok", near_end + TRUSTED_SECS).is_none());
        assert!(store.saved(&d).is_empty());
    }

    #[test]
    fn load_drops_expired_devices() {
        let store = TempStore::new("reload");
        let d = store.open(T0);
        d.add_at("old", "old".into(), true, T0);
        d.add_at("new", "new".into(), true, T0 + 100);

        d.flush();
        let reopened = store.open(T0 + TRUSTED_SECS);
        assert!(reopened.check_at("old", T0 + TRUSTED_SECS).is_none());
        assert!(reopened.check_at("new", T0 + TRUSTED_SECS).is_some());
        assert_eq!(
            store.saved(&reopened).len(),
            1,
            "expired entry also removed from disk"
        );
    }

    #[test]
    fn writes_are_coalesced_and_end_with_latest_state() {
        let store = TempStore::new("burst");
        let d = store.open(T0);
        for i in 0..200 {
            d.add_at(&format!("tok{i}"), format!("device {i}"), true, T0 + i);
        }
        d.remove_token("tok0");
        let saved = store.saved(&d);
        assert_eq!(saved.len(), 199);
        assert!(!saved.contains_key(&hash("tok0")));
        assert!(!std::path::Path::new(&format!("{}.tmp", store.0)).exists());
    }

    #[test]
    fn unreadable_file_starts_empty() {
        let store = TempStore::new("corrupt");
        std::fs::write(&store.0, "not json").unwrap();
        assert!(store.open(T0).list_at(None, T0).is_empty());
    }

    #[test]
    fn list_marks_current_and_sorts_by_last_use() {
        let store = TempStore::new("list");
        let d = store.open(T0);
        d.add_at("a", "A".into(), true, T0);
        d.add_at("b", "B".into(), false, T0 + 10);
        d.add_at("c", "C".into(), true, T0 + 5);

        let list = d.list_at(Some("c"), T0 + 20);
        let labels: Vec<&str> = list.iter().map(|(_, dev, _)| dev.label.as_str()).collect();
        assert_eq!(labels, ["B", "C", "A"]);
        let current: Vec<bool> = list.iter().map(|(_, _, me)| *me).collect();
        assert_eq!(current, [false, true, false]);
        assert!(list.iter().all(|(id, _, _)| id.len() == 12));
    }

    #[test]
    fn remove_by_id_token_and_others() {
        let store = TempStore::new("remove");
        let d = store.open(T0);
        for token in ["a", "b", "c", "d"] {
            d.add_at(token, token.into(), true, T0);
        }
        let id_of_b = public_id(&hash("b"));
        d.remove_id(&id_of_b);
        d.remove_id("no-such-id");
        d.remove_token("c");
        assert_eq!(d.list_at(None, T0).len(), 2);

        d.remove_others("a");
        let left = d.list_at(Some("a"), T0);
        assert_eq!(left.len(), 1);
        assert!(left[0].2);
        assert_eq!(store.saved(&d).len(), 1);
    }

    #[tokio::test]
    async fn signed_out_completes_on_every_kind_of_removal() {
        let store = TempStore::new("signed-out");
        let d = store.open(now());
        let wait = Duration::from_millis(50);
        for token in ["a", "b", "c", "keep"] {
            d.add(token, token.into(), true);
        }
        let check = |token: &'static str| tokio::time::timeout(wait, d.signed_out(token));
        assert!(check("a").await.is_err(), "still signed in");

        let by_token = async { tokio::join!(check("a"), async { d.remove_token("a") }).0 };
        assert!(by_token.await.is_ok());
        let id = public_id(&hash("b"));
        let by_id = async { tokio::join!(check("b"), async { d.remove_id(&id) }).0 };
        assert!(by_id.await.is_ok());
        let others = async { tokio::join!(check("c"), async { d.remove_others("keep") }).0 };
        assert!(others.await.is_ok());

        assert!(check("keep").await.is_err());
        d.add_at("old", "old".into(), false, now() - SESSION_SECS);
        assert!(check("old").await.is_ok(), "expired");
    }

    #[test]
    fn user_agent_labels() {
        let cases = [
            ("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0", "Edge on Windows"),
            ("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36", "Chrome on Windows"),
            ("Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36", "Chrome on Android"),
            ("Mozilla/5.0 (Linux; Android 14; SM-S918B) AppleWebKit/537.36 (KHTML, like Gecko) SamsungBrowser/26.0 Chrome/122.0.0.0 Mobile Safari/537.36", "Samsung Internet on Android"),
            ("Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1", "Safari on iPhone"),
            ("Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/131.0.6778.73 Mobile/15E148 Safari/604.1", "Chrome on iPhone"),
            ("Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) FxiOS/133.0 Mobile/15E148 Safari/605.1.15", "Firefox on iPhone"),
            ("Mozilla/5.0 (iPad; CPU OS 17_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Mobile/15E148 Safari/604.1", "Safari on iPad"),
            ("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15", "Safari on Mac"),
            ("Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0", "Firefox on Linux"),
            ("curl/8.5.0", "Browser on unknown device"),
            ("", "Browser on unknown device"),
        ];
        for (ua, want) in cases {
            assert_eq!(label_from_user_agent(ua), want, "{ua}");
        }
    }

    #[test]
    fn the_password_is_good_for_ten_minutes_and_not_across_a_restart() {
        let store = TempStore::new("proved");
        let d = store.open(T0);
        d.add_at("tok", "Phone".into(), true, T0);
        assert!(d.proved_at("tok", T0) && d.proved_at("tok", T0 + 599));
        assert!(!d.proved_at("tok", T0 + 600));
        assert!(!d.proved_at("tok", T0 - 1), "the clock was set back");
        assert!(!d.proved_at("other", T0));
        d.prove_at("tok", T0 + 1000);
        d.prove_at("other", T0 + 1000);
        assert!(d.proved_at("tok", T0 + 1500) && !d.proved_at("other", T0 + 1000));
        d.flush();
        drop(d);
        let d = store.open(T0 + 1001);
        assert!(d.check_at("tok", T0 + 1001).is_some());
        assert!(!d.proved_at("tok", T0 + 1001));
    }
}
