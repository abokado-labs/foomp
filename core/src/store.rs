//! What the app keeps on disk: its identity, settings and recent transfers.

use anyhow::{Context, Result};
use localsend::crypto::cert::generate_self_signed;
use localsend::util::filename::{Rules, sanitize};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Other devices recognise this one by its certificate, so it is made once
/// and kept.
#[derive(Clone, Serialize, Deserialize)]
pub struct Identity {
    pub cert_pem: String,
    pub key_pem: String,
    pub fingerprint: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Trusted {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub name: String,
    pub save_dir: PathBuf,
    /// Senders must enter this first, when set.
    #[serde(default)]
    pub pin: Option<String>,
    /// Devices whose files are accepted without asking.
    #[serde(default)]
    pub trusted: Vec<Trusted>,
    /// Devices added by address, as "host:port", for networks where they do
    /// not find each other.
    #[serde(default)]
    pub addresses: Vec<String>,
    /// Whether the app looks for a newer version of itself.
    #[serde(default = "yes")]
    pub check_updates: bool,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Recent {
    pub what: String,
    pub device: String,
    pub sent: bool,
    /// Seconds since 1970.
    pub at: u64,
    /// Where a received file is, or its folder when there were several.
    pub path: Option<PathBuf>,
}

pub fn load_identity(dir: &Path) -> Result<Identity> {
    let path = dir.join("identity.json");
    if let Some(identity) = load(&path) {
        return Ok(identity);
    }
    let cert = generate_self_signed()?;
    let identity = Identity {
        cert_pem: cert.certificate_pem,
        key_pem: cert.private_key_pem,
        fingerprint: cert.fingerprint,
    };
    save(&path, &identity)?;
    Ok(identity)
}

/// Copies what the app kept under its earlier name, once. The old folder stays.
/// The identity goes last: until it is there, the next start tries again.
pub fn adopt(old: &Path, new: &Path) {
    if new.join("identity.json").exists() || !old.join("identity.json").exists() {
        return;
    }
    let _ = std::fs::create_dir_all(new);
    for name in ["settings.json", "recent.json", "identity.json"] {
        let _ = std::fs::copy(old.join(name), new.join(name));
    }
}

/// Reads a file written by [`save`]. An unreadable one is set aside, not
/// deleted, and treated as missing.
pub fn load<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let bytes = std::fs::read(path).ok()?;
    let value = serde_json::from_slice(&bytes).ok();
    if value.is_none() {
        let _ = std::fs::rename(path, path.with_extension("unreadable"));
    }
    value
}

/// Writes through a temporary file, so a crash cannot leave half a file.
/// Only the owner can read it: the identity holds the private key.
pub fn save<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    use std::io::Write;
    let temp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&temp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&temp).with_context(|| format!("Could not write {}", temp.display()))?;
    file.write_all(&serde_json::to_vec_pretty(value)?)?;
    file.sync_all()?;
    std::fs::rename(&temp, path).with_context(|| format!("Could not write {}", path.display()))
}

/// Creates an empty file for an incoming transfer. The sender picks the name,
/// so it must not leave `dir` and never replaces a file that is already there.
///
/// Folders are always new too: a request shows only a count, so it must not
/// slip files into a folder the user already has. `folders` remembers, for one
/// transfer, what each folder was called in the end.
pub fn reserve(dir: &Path, name: &str, folders: &mut HashMap<String, String>) -> Result<PathBuf> {
    let legal = |part: &str| sanitize(part, Rules::current());
    let mut parts: Vec<String> = name.split(['/', '\\']).filter(|p| !matches!(p.trim(), "" | "." | "..")).map(legal).collect();
    let file = parts.pop().unwrap_or_else(|| "file".into());
    let root = dir.canonicalize().with_context(|| format!("{} is not available", dir.display()))?;
    let mut parent = root.clone();
    if let Some(top) = parts.first_mut() {
        if !folders.contains_key(top) {
            folders.insert(top.clone(), new_folder(&root, top)?);
        }
        *top = folders[top].clone();
    }
    for folder in &parts {
        parent.push(folder);
        // One level at a time, so that a link in the save folder is noticed
        // before anything is created behind it.
        if !parent.exists() {
            std::fs::create_dir(&parent).or_else(|e| if parent.is_dir() { Ok(()) } else { Err(e) })?;
        }
        anyhow::ensure!(parent.canonicalize()?.starts_with(&root), "{name} would be saved outside the chosen folder");
    }
    let (stem, extension) = match file.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem, format!(".{extension}")),
        _ => (file.as_str(), String::new()),
    };
    let mut path = parent.join(&file);
    for i in 2.. {
        match std::fs::File::create_new(&path) {
            Ok(_) => break,
            // Windows says "access denied", not "already exists", for a folder.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists || path.is_dir() => path = parent.join(format!("{stem} ({i}){extension}")),
            Err(e) => return Err(e).with_context(|| format!("Could not create {}", path.display())),
        }
    }
    Ok(path)
}

fn new_folder(root: &Path, name: &str) -> Result<String> {
    let mut free = name.to_owned();
    for i in 2.. {
        match std::fs::create_dir(root.join(&free)) {
            Ok(()) => break,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => free = format!("{name} ({i})"),
            Err(e) => return Err(e).with_context(|| format!("Could not create {}", root.join(&free).display())),
        }
    }
    Ok(free)
}

/// Marks a file as coming from another computer, as browsers do. On macOS the
/// app's Info.plist (LSFileQuarantineEnabled) does this.
pub fn mark_downloaded(_path: &Path) {
    #[cfg(windows)]
    {
        let mut stream = _path.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        let _ = std::fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostile_names_stay_in_the_folder() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("in");
        std::fs::create_dir(&dir).unwrap();
        let root = dir.canonicalize().unwrap();
        for name in ["../../evil", "/etc/evil", "..\\..\\evil.dll", "a/../../../evil", "..", ".", "", "/", "C:\\evil", "a/..", "\u{202e}gpj.exe", "nul\0byte"] {
            let path = reserve(&dir, name, &mut HashMap::new()).unwrap();
            assert!(path.canonicalize().unwrap().starts_with(&root), "{name:?} went to {path:?}");
            assert!(path.is_file());
        }
        assert_eq!(std::fs::read_dir(base.path()).unwrap().count(), 1);
    }

    #[test]
    fn nothing_is_overwritten_and_folders_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("a.txt"), "mine").unwrap();
        std::fs::create_dir(root.join("Mine")).unwrap();
        let mut folders = HashMap::new();
        let mut reserve = |name| reserve(&root, name, &mut folders).unwrap().strip_prefix(&root).unwrap().to_owned();
        assert_eq!(reserve("a.txt"), Path::new("a (2).txt"));
        assert_eq!(reserve("a.txt"), Path::new("a (3).txt"));
        assert_eq!(reserve("Trip/day 1/x.nef"), Path::new("Trip/day 1/x.nef"));
        assert_eq!(reserve("Trip/y.nef"), Path::new("Trip/y.nef"));
        assert_eq!(reserve("Mine/.vscode/tasks.json"), Path::new("Mine (2)/.vscode/tasks.json"));
        assert_eq!(reserve("Mine/b.txt"), Path::new("Mine (2)/b.txt"));
        assert_eq!(std::fs::read_dir(root.join("Mine")).unwrap().count(), 0);
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "mine");
    }

    #[cfg(unix)]
    #[test]
    fn links_out_of_the_folder_are_not_followed() {
        let base = tempfile::tempdir().unwrap();
        let (dir, outside) = (base.path().join("in"), base.path().join("outside"));
        std::fs::create_dir(&dir).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("link")).unwrap();
        let path = reserve(&dir, "link/sub/evil", &mut HashMap::new()).unwrap();
        assert!(path.ends_with("link (2)/sub/evil"));
        // Even if one appears while a transfer is running.
        std::os::unix::fs::symlink(&outside, dir.join("link (2)/later")).unwrap();
        assert!(reserve(&dir, "link/later/evil", &mut HashMap::from([("link".into(), "link (2)".into())])).is_err());
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    }

    #[test]
    fn identity_is_kept_and_private() {
        let dir = tempfile::tempdir().unwrap();
        let first = load_identity(dir.path()).unwrap();
        assert_eq!(first.fingerprint, load_identity(dir.path()).unwrap().fingerprint);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join("identity.json")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::write(dir.path().join("identity.json"), "{broken").unwrap();
        assert_ne!(first.fingerprint, load_identity(dir.path()).unwrap().fingerprint);
        assert!(dir.path().join("identity.unreadable").exists());
    }

    #[test]
    fn data_under_the_earlier_name_is_adopted_once() {
        let base = tempfile::tempdir().unwrap();
        let (old, new) = (base.path().join("old"), base.path().join("new"));
        adopt(&old, &new);
        assert!(!new.exists());
        std::fs::create_dir(&old).unwrap();
        let identity = load_identity(&old).unwrap();
        std::fs::write(old.join("settings.json"), "mine").unwrap();
        adopt(&old, &new);
        assert_eq!(load_identity(&new).unwrap().fingerprint, identity.fingerprint);
        assert_eq!(std::fs::read_to_string(new.join("settings.json")).unwrap(), "mine");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(new.join("identity.json")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // What has changed since then stays.
        std::fs::write(new.join("settings.json"), "newer").unwrap();
        adopt(&old, &new);
        assert_eq!(std::fs::read_to_string(new.join("settings.json")).unwrap(), "newer");
        assert!(old.join("identity.json").exists());
    }
}
