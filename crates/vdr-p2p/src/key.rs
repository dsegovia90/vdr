//! Who an endpoint is: its public id, and the secret key file it comes from.

use std::{fmt, path::Path, str::FromStr};

/// The public id of an endpoint: what people dial (`iroh://<id>`), and what everything in
/// the app is keyed on.
///
/// Printed as 64 lowercase hex digits, the same string 0.11 printed, so ids already
/// handed out and saved keep working. Parsed from that or from the base32 form iroh also
/// accepts.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PeerId(pub(crate) iroh::EndpointId);

impl PeerId {
    /// The id's 32 bytes, an ed25519 public key.
    pub fn to_bytes(&self) -> [u8; 32] {
        *self.0.as_bytes()
    }

    /// The id with these bytes, if they are an ed25519 public key.
    pub fn from_bytes(bytes: &[u8; 32]) -> Result<Self, InvalidPeerId> {
        iroh::EndpointId::from_bytes(bytes).map(Self).map_err(|_| InvalidPeerId)
    }

    /// The first ten hex digits, for a log line.
    pub fn short(&self) -> String {
        self.0.fmt_short().to_string()
    }
}

impl fmt::Display for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl fmt::Debug for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PeerId({})", self.short())
    }
}

impl FromStr for PeerId {
    type Err = InvalidPeerId;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        iroh::EndpointId::from_str(text).map(Self).map_err(|_| InvalidPeerId)
    }
}

/// A string or bytes that are not an endpoint id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("not an endpoint id")]
pub struct InvalidPeerId;

/// Where an endpoint's secret key comes from.
#[derive(Clone, PartialEq, Eq)]
pub enum Key {
    /// A file holding the key as hex, created with a new key when missing.
    ///
    /// The format is the one 0.11 (moq-tokio 0.19) wrote and read, so the id people were
    /// given survives the upgrade. Created private (0600) and exclusively; refused when
    /// others can read it, or when it is not a regular file, so the key cannot leak
    /// through a loose mode or a link.
    File(std::path::PathBuf),
    /// The key itself, as the hex 0.11's `--secret` took: for a run that must be a
    /// given identity without a file. Never printed, not even by `Debug`.
    Secret(String),
    /// A new key for this run only: a throwaway identity.
    Throwaway,
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(path) => f.debug_tuple("File").field(path).finish(),
            Self::Secret(_) => f.write_str("Secret(..)"),
            Self::Throwaway => f.write_str("Throwaway"),
        }
    }
}

/// Why the key could not be had.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum KeyError {
    /// Reading, creating or checking the file failed.
    #[error("the identity key file: {0}")]
    Io(#[from] std::io::Error),
    /// The file does not hold a key.
    #[error("the identity key file does not hold a key")]
    Malformed,
}

impl Key {
    pub(crate) fn load(&self) -> Result<iroh::SecretKey, KeyError> {
        match self {
            Self::Throwaway => Ok(iroh::SecretKey::generate()),
            Self::Secret(text) => iroh::SecretKey::from_str(text.trim()).map_err(|_| KeyError::Malformed),
            Self::File(path) => {
                let generated = hex(&iroh::SecretKey::generate());
                let stored = load_or_create(path, &generated)?;
                iroh::SecretKey::from_str(stored.trim()).map_err(|_| KeyError::Malformed)
            }
        }
    }
}

fn hex(secret: &iroh::SecretKey) -> String {
    secret.to_bytes().iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The key at `path`, or `generated` written there if there is none.
fn load_or_create(path: &Path, generated: &str) -> std::io::Result<String> {
    use std::io::{Read as _, Write as _};

    let mut create = std::fs::OpenOptions::new();
    create.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        create.mode(0o600);
    }
    match create.open(path) {
        Ok(mut file) => {
            file.write_all(generated.as_bytes())?;
            file.flush()?;
            return Ok(generated.to_owned());
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    // Not through a link: the file itself is what must be private.
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "it is not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o044 != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "others can read it; use chmod 600",
            ));
        }
    }
    let mut contents = String::new();
    std::fs::File::open(path)?.read_to_string(&mut contents)?;
    Ok(contents)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("vdr-p2p-key-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_new_key_is_written_private_and_read_back_the_same() {
        let dir = folder("new");
        let key = Key::File(dir.join("identity"));
        let first = key.load().unwrap().public();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("identity")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(key.load().unwrap().public(), first);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A key file 0.11 wrote keeps the id people were given.
    #[test]
    fn a_key_written_by_moq_tokio_keeps_its_endpoint_id() {
        let dir = folder("kept");
        let path = dir.join("identity");
        let text = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
        load_or_create(&path, text).unwrap();
        let id = Key::File(path).load().unwrap().public();
        assert_eq!(id, iroh::SecretKey::from_str(text).unwrap().public());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_key_others_can_read_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = folder("shared");
        let path = dir.join("identity");
        std::fs::write(&path, "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(Key::File(path).load(), Err(KeyError::Io(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_refused() {
        let dir = folder("link");
        let real = dir.join("real");
        load_or_create(&real, "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f").unwrap();
        let link = dir.join("identity");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(matches!(Key::File(link).load(), Err(KeyError::Io(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_without_a_key_is_refused() {
        let dir = folder("junk");
        let path = dir.join("identity");
        load_or_create(&path, "not a key").unwrap();
        assert!(matches!(Key::File(path).load(), Err(KeyError::Malformed)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A key given as hex is that key, and is never printed.
    #[test]
    fn a_key_given_as_hex_is_used_and_never_printed() {
        let text = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
        let key = Key::Secret(text.to_string());
        assert_eq!(key.load().unwrap().public(), iroh::SecretKey::from_str(text).unwrap().public());
        assert!(!format!("{key:?}").contains("0001"));
        assert!(matches!(Key::Secret("nope".into()).load(), Err(KeyError::Malformed)));
    }

    /// The id prints as 0.11 printed it, and reads back from that and from iroh's.
    #[test]
    fn an_id_prints_as_hex_and_reads_back() {
        let secret = iroh::SecretKey::from_bytes(&[7; 32]);
        let id = PeerId(secret.public());
        let text = id.to_string();
        assert_eq!(text.len(), 64);
        assert!(text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        assert_eq!(text, secret.public().to_string());
        assert_eq!(text.parse::<PeerId>().unwrap(), id);
        assert_eq!(PeerId::from_bytes(&id.to_bytes()).unwrap(), id);
        assert!("relay.example.com".parse::<PeerId>().is_err());
    }
}
