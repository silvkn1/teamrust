//! The PIN of the app lock: its hash, where it is kept, and the pause after wrong tries.
//! The lock covers the screen. It encrypts nothing on the disk.

use std::fmt;
use std::num::NonZeroU32;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ring::pbkdf2;
use ring::rand::{SecureRandom, SystemRandom};

pub const PIN_MIN: usize = 6;
pub const PIN_MAX: usize = 12;
pub const PIN_ROUNDS: u32 = 600_000;
/// Wrong tries before the first pause.
pub const FREE_TRIES: u32 = 5;
const FIRST_WAIT_SECS: u64 = 30;
const LONGEST_WAIT_SECS: u64 = 15 * 60;
const SALT_LEN: usize = 16;
const HASH_LEN: usize = 32;
const SERVICE: &str = "teamrust.app-lock";
/// Kept instead of a hash once the lock was turned off. Each context has its own database
/// and shares the entry, so a missing entry could not be told from a lost one.
pub const KEPT_OFF: &str = "off";
/// A keyring call that takes longer counts as failed, so none can block the start.
const KEYRING_WAIT: Duration = Duration::from_secs(5);

pub fn valid_pin(pin: &str) -> bool {
    (PIN_MIN..=PIN_MAX).contains(&pin.len()) && pin.bytes().all(|byte| byte.is_ascii_digit())
}

/// The pause that follows the `failed`th wrong try in a row.
pub fn wait_after(failed: u32) -> Option<Duration> {
    let doublings = failed.checked_sub(FREE_TRIES)?.min(16);
    let secs = (FIRST_WAIT_SECS << doublings).min(LONGEST_WAIT_SECS);
    Some(Duration::from_secs(secs))
}

#[derive(Clone, PartialEq, Eq)]
pub struct PinHash {
    rounds: NonZeroU32,
    salt: [u8; SALT_LEN],
    hash: [u8; HASH_LEN],
}

impl fmt::Debug for PinHash {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PinHash(..)")
    }
}

impl PinHash {
    /// Takes a moment by design: run it off the UI thread. `None` without a random source.
    pub fn new(pin: &str, rounds: u32) -> Option<PinHash> {
        let rounds = NonZeroU32::new(rounds)?;
        let mut salt = [0; SALT_LEN];
        SystemRandom::new().fill(&mut salt).ok()?;
        let mut hash = [0; HASH_LEN];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            rounds,
            &salt,
            pin.as_bytes(),
            &mut hash,
        );
        Some(PinHash { rounds, salt, hash })
    }

    /// Compares in constant time. As slow as `new`.
    pub fn matches(&self, pin: &str) -> bool {
        pbkdf2::verify(
            pbkdf2::PBKDF2_HMAC_SHA256,
            self.rounds,
            &self.salt,
            pin.as_bytes(),
            &self.hash,
        )
        .is_ok()
    }

    /// The text kept in the keyring.
    pub fn encode(&self) -> String {
        format!("v1:{}:{}:{}", self.rounds, hex(&self.salt), hex(&self.hash))
    }

    pub fn decode(text: &str) -> Option<PinHash> {
        let mut parts = text.split(':');
        if parts.next()? != "v1" {
            return None;
        }
        let rounds = NonZeroU32::new(parts.next()?.parse().ok()?)?;
        let salt = unhex(parts.next()?)?;
        let hash = unhex(parts.next()?)?;
        parts
            .next()
            .is_none()
            .then_some(PinHash { rounds, salt, hash })
    }
}

/// The keyring entry: the hash and, after a `;`, the wrong tries in a row. They are kept
/// together, so another database does not start the count over.
pub fn encode_kept(hash: &PinHash, failed: u32) -> String {
    format!("{};{failed}", hash.encode())
}

pub fn decode_kept(text: &str) -> Option<(PinHash, u32)> {
    let (hash, failed) = match text.split_once(';') {
        Some((hash, failed)) => (hash, failed.parse().ok()?),
        None => (text, 0),
    };
    Some((PinHash::decode(hash)?, failed))
}

fn within<T: Send + 'static>(
    limit: Duration,
    operation: impl FnOnce() -> Result<T, VaultError> + Send + 'static,
) -> Result<T, VaultError> {
    let (sender, receiver) = std::sync::mpsc::channel();
    // Detached: a keyring that never answers keeps this thread, not the caller.
    std::thread::Builder::new()
        .spawn(move || {
            let _ = sender.send(operation());
        })
        .map_err(|_| VaultError)?;
    receiver.recv_timeout(limit).unwrap_or(Err(VaultError))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != N * 2 || !text.is_ascii() {
        return None;
    }
    let mut bytes = [0; N];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(bytes)
}

/// The keyring did not answer. Carries nothing, so nothing secret reaches a log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VaultError;

/// Where the PIN hash is kept. Every call may block: never call one on the UI thread.
pub trait PinVault: Send + Sync {
    fn load(&self) -> Result<Option<String>, VaultError>;
    fn save(&self, encoded: &str) -> Result<(), VaultError>;
    fn delete(&self) -> Result<(), VaultError>;
}

pub struct KeyringVault {
    user: String,
}

impl KeyringVault {
    /// `user` names the app account, so `--account` setups keep their own PIN.
    pub fn new(user: impl Into<String>) -> Self {
        KeyringVault { user: user.into() }
    }

    fn with_entry<T: Send + 'static>(
        &self,
        operation: impl FnOnce(keyring::Entry) -> Result<T, keyring::Error> + Send + 'static,
    ) -> Result<T, VaultError> {
        let user = self.user.clone();
        // A thread of its own, as for the other secrets: Secret Service drives its own runtime.
        within(KEYRING_WAIT, move || {
            let _turn = crate::keyring_lock();
            keyring::Entry::new(SERVICE, &user)
                .and_then(operation)
                .map_err(|_| VaultError)
        })
    }
}

impl PinVault for KeyringVault {
    fn load(&self) -> Result<Option<String>, VaultError> {
        self.with_entry(|entry| match entry.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(error),
        })
    }

    fn save(&self, encoded: &str) -> Result<(), VaultError> {
        let encoded = encoded.to_owned();
        self.with_entry(move |entry| entry.set_password(&encoded))
    }

    fn delete(&self) -> Result<(), VaultError> {
        self.with_entry(|entry| match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(error),
        })
    }
}

/// For `--demo` and tests: nothing leaves the process.
#[derive(Default)]
pub struct MemoryVault {
    secret: Mutex<Option<String>>,
    broken: bool,
    read_only: AtomicBool,
}

impl MemoryVault {
    /// Stands for a keyring that reads but refuses every change.
    pub fn set_read_only(&self, read_only: bool) {
        self.read_only.store(read_only, Ordering::Relaxed);
    }

    fn writable(&self) -> Result<(), VaultError> {
        (!self.read_only.load(Ordering::Relaxed))
            .then_some(())
            .ok_or(VaultError)
    }

    /// Stands for a keyring that cannot be read.
    pub fn broken() -> Self {
        MemoryVault {
            secret: Mutex::new(None),
            broken: true,
            read_only: AtomicBool::new(false),
        }
    }

    fn secret(&self) -> Result<std::sync::MutexGuard<'_, Option<String>>, VaultError> {
        if self.broken {
            return Err(VaultError);
        }
        self.secret.lock().map_err(|_| VaultError)
    }
}

impl PinVault for MemoryVault {
    fn load(&self) -> Result<Option<String>, VaultError> {
        Ok(self.secret()?.clone())
    }

    fn save(&self, encoded: &str) -> Result<(), VaultError> {
        self.writable()?;
        *self.secret()? = Some(encoded.to_owned());
        Ok(())
    }

    fn delete(&self) -> Result<(), VaultError> {
        self.writable()?;
        *self.secret()? = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        MemoryVault, PinHash, PinVault, VaultError, decode_kept, encode_kept, valid_pin,
        wait_after, within,
    };

    #[test]
    fn the_wrong_tries_are_kept_with_the_hash() {
        let hash = PinHash::new("482915", 1).unwrap();
        assert_eq!(decode_kept(&encode_kept(&hash, 7)), Some((hash.clone(), 7)));
        assert_eq!(decode_kept(&hash.encode()), Some((hash.clone(), 0)));
        assert_eq!(decode_kept(&format!("{};x", hash.encode())), None);
    }

    #[test]
    fn a_keyring_that_never_answers_counts_as_an_error() {
        let (_keep, never) = std::sync::mpsc::channel::<()>();
        let answer = within(Duration::from_millis(20), move || {
            never.recv().map_err(|_| VaultError)
        });
        assert_eq!(answer, Err(VaultError));
    }

    #[test]
    fn a_pin_has_6_to_12_digits() {
        for pin in ["123456", "123456789012"] {
            assert!(valid_pin(pin), "{pin}");
        }
        for pin in ["12345", "1234567890123", "12345a", "abcdef", "12 456", ""] {
            assert!(!valid_pin(pin), "{pin}");
        }
    }

    #[test]
    fn only_the_right_pin_matches_also_after_the_keyring_round_trip() {
        let kept = PinHash::new("482915", 1000).unwrap().encode();
        let hash = PinHash::decode(&kept).unwrap();
        assert!(hash.matches("482915"));
        assert!(!hash.matches("482916"));
        assert!(!hash.matches(""));
        assert_eq!(PinHash::decode("v1:0:00:00"), None);
        assert_eq!(PinHash::decode("damaged"), None);
    }

    #[test]
    fn the_same_pin_never_gives_the_same_hash() {
        let first = PinHash::new("482915", 1000).unwrap();
        let second = PinHash::new("482915", 1000).unwrap();
        assert_ne!(first.hash, second.hash);
        assert_ne!(first.salt, second.salt);
    }

    #[test]
    fn debug_output_shows_no_hash() {
        let hash = PinHash::new("482915", 1000).unwrap();
        assert_eq!(format!("{hash:?}"), "PinHash(..)");
    }

    #[test]
    fn the_wait_starts_after_5_wrong_tries_and_doubles_to_15_minutes() {
        let secs: Vec<_> = (4..=12)
            .map(|failed| wait_after(failed).map(|wait| wait.as_secs()))
            .collect();
        assert_eq!(
            secs,
            [
                None,
                Some(30),
                Some(60),
                Some(120),
                Some(240),
                Some(480),
                Some(900),
                Some(900),
                Some(900)
            ]
        );
        assert_eq!(wait_after(u32::MAX), Some(Duration::from_secs(900)));
    }

    #[test]
    fn a_broken_keyring_answers_with_an_error() {
        assert!(MemoryVault::broken().load().is_err());
    }
}
