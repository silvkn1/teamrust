//! A named account runs as its own instance beside the default one: own data, own sign-in
//! browser, own ports. Without an account every name, path and port stays the default.

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use directories::ProjectDirs;

use crate::store::DATA_DIR_NAME;

pub const ACCOUNT_FLAG: &str = "--account";
const MAX_NAME_LENGTH: usize = 32;
const PORT_SPAN: u32 = 1000;
const PORT_PROBES: u32 = 8;

static SELECTION: Selection = Selection::new();
static PROCESS: OnceLock<Account> = OnceLock::new();

/// Once anything has read the account, selecting one would leave names already derived from
/// the default behind, so `select` refuses.
struct Selection {
    name: OnceLock<String>,
    read: AtomicBool,
}

impl Selection {
    const fn new() -> Selection {
        Selection {
            name: OnceLock::new(),
            read: AtomicBool::new(false),
        }
    }

    fn select(&self, name: &str) -> Result<(), String> {
        validate(name)?;
        if self.read.load(Ordering::SeqCst) {
            return Err("the account was read before it was selected".to_owned());
        }
        self.name
            .set(name.to_owned())
            .map_err(|_| "the account is already set".to_owned())
    }

    fn current(&self) -> Option<&str> {
        self.read.store(true, Ordering::SeqCst);
        self.name.get().map(String::as_str)
    }
}

fn validate(name: &str) -> Result<(), String> {
    if is_valid_name(name) {
        Ok(())
    } else {
        Err(format!(
            "invalid account name {name:?}: use 1 to {MAX_NAME_LENGTH} characters from a-z, 0-9, - and _"
        ))
    }
}

/// The name ends up in paths, socket names and the window class.
fn is_valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_LENGTH
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
        })
}

/// Set once at start, before anything resolves a path.
pub fn select(name: &str) -> Result<(), String> {
    SELECTION.select(name)
}

/// The account this process was started for. Names that belong to the process (the single
/// instance socket, the window class, the tray, autostart, logs) derive from it. A session uses
/// its own [`Account`].
pub fn process() -> &'static Account {
    PROCESS.get_or_init(|| Account::unchecked(SELECTION.current()))
}

/// The default account (no name) or a named one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Account(Option<Arc<str>>);

impl Account {
    pub fn named(name: &str) -> Result<Account, String> {
        validate(name)?;
        Ok(Account::unchecked(Some(name)))
    }

    fn unchecked(name: Option<&str>) -> Account {
        Account(name.map(Arc::from))
    }

    pub fn name(&self) -> Option<&str> {
        self.0.as_deref()
    }

    pub fn dirs(&self) -> Option<ProjectDirs> {
        named_dirs(DATA_DIR_NAME, self.name())
    }

    /// The account's local data folder: its caches, context, orgs and sign-out marker.
    pub fn data_local_dir(&self) -> Option<PathBuf> {
        self.dirs()
            .map(|directories| directories.data_local_dir().to_path_buf())
    }

    pub fn scoped<'a>(&self, base: &'a str) -> Cow<'a, str> {
        scoped_for(base, self.name())
    }

    /// The ports this account's sign-in browser may use, in the order to try them.
    pub fn port_candidates(&self, base: u16) -> Vec<u16> {
        ports_for(base, self.name())
    }

    /// Ports the sign-in browser falls back to when another browser holds every candidate.
    pub fn fallback_ports(&self, base: u16) -> Vec<u16> {
        fallback_ports_for(base, self.name())
    }

    /// The flags that start this same account again.
    pub fn arguments(&self) -> Vec<String> {
        arguments_for(self.name())
    }
}

fn arguments_for(account: Option<&str>) -> Vec<String> {
    account
        .map(|name| vec![ACCOUNT_FLAG.to_owned(), name.to_owned()])
        .unwrap_or_default()
}

fn named_dirs(base: &str, account: Option<&str>) -> Option<ProjectDirs> {
    ProjectDirs::from("", "", &scoped_for(base, account))
}

pub fn scoped_for<'a>(base: &'a str, account: Option<&str>) -> Cow<'a, str> {
    match account {
        Some(name) => Cow::Owned(format!("{base}-{name}")),
        None => Cow::Borrowed(base),
    }
}

/// Stable across runs and builds, so a restarted instance finds the browser it left running.
/// An account never gets `base`, the port of the default account.
fn ports_for(base: u16, account: Option<&str>) -> Vec<u16> {
    let Some(name) = account else {
        return vec![base];
    };
    let room = u32::from(u16::MAX - base).saturating_sub(PORT_PROBES - 1);
    let first = u32::from(base) + 1 + fnv1a(name.as_bytes()) % PORT_SPAN.min(room).max(1);
    (first..first + PORT_PROBES)
        .filter_map(|port| u16::try_from(port).ok())
        .collect()
}

/// The default account falls back to the seven ports just below `base`, so a browser of another
/// profile on `base` (the user's Chrome with remote debugging on) does not block its sign-in.
/// Accounts only use ports above `base` and need no fallback.
fn fallback_ports_for(base: u16, account: Option<&str>) -> Vec<u16> {
    if account.is_some() {
        return Vec::new();
    }
    (1..PORT_PROBES as u16)
        .filter_map(|offset| base.checked_sub(offset))
        .filter(|port| *port > 0)
        .collect()
}

fn fnv1a(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5, |hash, byte| {
        (hash ^ u32::from(*byte)).wrapping_mul(0x0100_0193)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_an_account_names_and_ports_stay_the_default() {
        assert_eq!(scoped_for("teamrust", None), "teamrust");
        assert_eq!(ports_for(9222, None), [9222]);
    }

    #[test]
    fn only_the_default_account_falls_back_below_its_port() {
        assert_eq!(
            fallback_ports_for(9222, None),
            [9221, 9220, 9219, 9218, 9217, 9216, 9215]
        );
        assert_eq!(fallback_ports_for(3, None), [2, 1]);
        assert!(fallback_ports_for(9222, Some("work")).is_empty());
    }

    #[test]
    fn an_account_suffixes_names() {
        assert_eq!(scoped_for("teamrust", Some("work")), "teamrust-work");
    }

    #[test]
    fn an_account_port_is_stable_and_never_the_default() {
        let ports = ports_for(9222, Some("work"));
        assert_eq!(ports, ports_for(9222, Some("work")));
        assert_eq!(ports.len(), PORT_PROBES as usize);
        assert!(ports.windows(2).all(|pair| pair[1] == pair[0] + 1));
        assert!((9223..=9222 + (PORT_SPAN + PORT_PROBES) as u16).contains(&ports[0]));
        assert_ne!(ports[0], ports_for(9222, Some("home"))[0]);
    }

    #[test]
    fn colliding_names_share_their_probe_order() {
        assert_eq!(ports_for(9222, Some("bad")), ports_for(9222, Some("work")));
    }

    #[test]
    fn ports_near_the_top_of_the_range_stay_valid_and_skip_the_base() {
        for base in [65000, 65530, u16::MAX - 1] {
            let ports = ports_for(base, Some("work"));
            assert!(!ports.is_empty(), "{base}");
            assert!(ports.iter().all(|port| *port > base), "{base}");
        }
    }

    #[test]
    fn an_account_is_selected_once_and_only_before_it_is_read() {
        let selection = Selection::new();
        assert!(selection.select("Work").is_err());
        selection.select("work").unwrap();
        assert!(selection.select("other").is_err());
        assert_eq!(selection.current(), Some("work"));

        let late = Selection::new();
        assert_eq!(late.current(), None);
        assert_eq!(
            late.select("work"),
            Err("the account was read before it was selected".to_owned())
        );
        assert_eq!(late.current(), None);
    }

    #[test]
    fn an_account_gets_a_sibling_data_folder_and_restart_flags() {
        let default = named_dirs(DATA_DIR_NAME, None).expect("home directory");
        let work = named_dirs(DATA_DIR_NAME, Some("work")).expect("home directory");
        let as_default =
            |path: &std::path::Path| path.to_string_lossy().replace("teamrust-work", "teamrust");
        for (work, default) in [
            (work.data_dir(), default.data_dir()),
            (work.data_local_dir(), default.data_local_dir()),
            (work.cache_dir(), default.cache_dir()),
        ] {
            assert_ne!(work, default);
            assert_eq!(as_default(work), default.to_string_lossy());
        }
        assert!(arguments_for(None).is_empty());
        assert_eq!(arguments_for(Some("work")), ["--account", "work"]);
    }

    #[test]
    fn an_account_answers_for_its_own_name() {
        assert!(Account::named("Work").is_err());
        let work = Account::named("work").unwrap();
        assert_eq!(work.name(), Some("work"));
        assert_eq!(work.scoped("teamrust"), "teamrust-work");
        assert_eq!(work.port_candidates(9222), ports_for(9222, Some("work")));
        assert!(work.fallback_ports(9222).is_empty());
        assert_eq!(work.arguments(), ["--account", "work"]);
        assert_eq!(work, work.clone());
        assert_ne!(work, Account::default());

        let default = Account::default();
        assert_eq!(default.name(), None);
        assert_eq!(default.scoped("teamrust"), "teamrust");
        assert_eq!(default.port_candidates(9222), [9222]);
        assert_eq!(default.fallback_ports(9222), fallback_ports_for(9222, None));
        assert!(default.arguments().is_empty());
    }

    #[test]
    fn two_accounts_in_one_process_keep_their_own_folders() {
        let work = Account::named("work")
            .unwrap()
            .dirs()
            .expect("home directory");
        let home = Account::named("home")
            .unwrap()
            .dirs()
            .expect("home directory");
        assert_ne!(work.data_local_dir(), home.data_local_dir());
        assert!(work.data_local_dir().to_string_lossy().contains("-work"));
        assert!(home.data_local_dir().to_string_lossy().contains("-home"));
    }

    #[test]
    fn names_that_could_leave_a_folder_are_rejected() {
        for name in ["", "../x", "a/b", "Work", "two words", &"x".repeat(33)] {
            assert!(!is_valid_name(name), "{name:?}");
        }
        for name in ["work", "client-2", "a_b"] {
            assert!(is_valid_name(name), "{name:?}");
        }
    }
}
