//! Our iroh identity, with no iroh transport behind it yet.
//!
//! moq-tokio carried iroh up to 0.19 (`moq_tokio::iroh`, `Client::with_iroh`,
//! a server's `iroh` endpoint) and dropped it after. Until our own transport
//! exists, this stands in for the endpoint so the rest of the app is
//! unchanged: it keeps our identity, the endpoint id people dial and
//! everything is keyed on, read from the same key file, and refuses every
//! iroh dial and accept with [`UNSUPPORTED`] instead of failing somewhere
//! less clear. Direct calls, hosting and `iroh://` rooms wait for it;
//! `http(s)` rooms do not need it.
//!
//! What replaces it: an `iroh::Endpoint` bound here, each dialled or accepted
//! connection turned into a `moq_net::Session` through moq-net's transport
//! traits (`moq_net::transport::poll`), since moq-tokio keeps its own
//! custom-session hooks private.

use std::str::FromStr as _;

/// What dialling or accepting over iroh says while there is no transport.
pub(crate) const UNSUPPORTED: &str =
    "direct calls, hosting and iroh:// rooms are not available in this build yet; join an http(s) room";

/// Whether members can connect to us, which hosting a room needs: they reach
/// a host by endpoint id, over iroh, so not until the transport exists. The
/// one place that says so: hosting is read through [`hosting`], and the
/// Topology tab's switch is disabled from this.
pub(crate) const ACCEPTS: bool = false;

/// The hosting switch as this build can honour it. The saved choice is left
/// as it is, so it takes effect again once [`ACCEPTS`] does; until then a
/// join is wired exactly as with hosting off, never as a host that turns
/// every member away.
pub(crate) fn hosting(wanted: bool) -> bool {
    wanted && ACCEPTS
}

/// Our identity. Binds nothing.
#[derive(Clone, Debug)]
pub(crate) struct Endpoint {
    secret: iroh::SecretKey,
}

impl Endpoint {
    pub(crate) fn id(&self) -> iroh::EndpointId {
        self.secret.public()
    }

    /// Dials a peer or relay over iroh: refused, see the module doc.
    pub(crate) fn dial(&self) -> Result<(), String> {
        Err(UNSUPPORTED.to_string())
    }

    /// Accepts sessions over iroh: refused, see the module doc.
    pub(crate) fn accept(&self) -> Result<(), String> {
        Err(UNSUPPORTED.to_string())
    }
}

/// The part of moq-tokio 0.19's `iroh::Config` the app set.
#[derive(Default)]
pub(crate) struct Config {
    pub enabled: Option<bool>,
    /// Hex, or a path to a file holding hex (created when missing).
    pub secret: Option<String>,
}

impl Config {
    /// Reads or makes the key, as moq-tokio 0.19 did, and binds nothing.
    ///
    /// The file is the one moq-tokio 0.19 wrote and read, in its format (the
    /// key as hex), with its rules: created private and exclusively, and
    /// refused when others can read it, so the endpoint id stays the one
    /// people were given and the key does not leak.
    pub(crate) async fn bind(self, _quic: &moq_tokio::quic::Config) -> Result<Option<Endpoint>, String> {
        if !self.enabled.unwrap_or(false) {
            return Ok(None);
        }
        let secret = match self.secret {
            Some(text) => match iroh::SecretKey::from_str(&text) {
                Ok(secret) => secret,
                Err(_) => {
                    let generated = hex(&iroh::SecretKey::generate());
                    let stored = load_or_create(std::path::Path::new(&text), &generated)
                        .map_err(|error| format!("the identity key file: {error}"))?;
                    iroh::SecretKey::from_str(stored.trim())
                        .map_err(|error| format!("the identity key file does not hold a key: {error}"))?
                }
            },
            None => iroh::SecretKey::generate(),
        };
        Ok(Some(Endpoint { secret }))
    }
}

fn hex(secret: &iroh::SecretKey) -> String {
    secret.to_bytes().iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The key at `path`, or `generated` written there if there is none.
fn load_or_create(path: &std::path::Path, generated: &str) -> std::io::Result<String> {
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
        let dir = std::env::temp_dir().join(format!("vdr-iroh-stub-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn config(path: &std::path::Path) -> Config {
        Config {
            enabled: Some(true),
            secret: Some(path.to_string_lossy().into_owned()),
        }
    }

    #[tokio::test]
    async fn a_new_key_is_written_private_and_read_back_the_same() {
        let dir = folder("new");
        let path = dir.join("identity");
        let quic = moq_tokio::quic::Config::default();
        let first = config(&path).bind(&quic).await.unwrap().unwrap().id();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let again = config(&path).bind(&quic).await.unwrap().unwrap().id();
        assert_eq!(first, again);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_key_written_by_moq_tokio_keeps_its_endpoint_id() {
        let dir = folder("kept");
        let path = dir.join("identity");
        let key = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
        load_or_create(&path, key).unwrap();
        let quic = moq_tokio::quic::Config::default();
        let id = config(&path).bind(&quic).await.unwrap().unwrap().id();
        assert_eq!(id, iroh::SecretKey::from_str(key).unwrap().public());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_key_others_can_read_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = folder("shared");
        let path = dir.join("identity");
        std::fs::write(&path, "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let quic = moq_tokio::quic::Config::default();
        assert!(config(&path).bind(&quic).await.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dialling_and_accepting_are_refused() {
        let endpoint = Endpoint {
            secret: iroh::SecretKey::generate(),
        };
        assert_eq!(endpoint.dial().unwrap_err(), UNSUPPORTED);
        assert_eq!(endpoint.accept().unwrap_err(), UNSUPPORTED);
    }

    /// Goes with `ACCEPTS`: while nothing can be accepted, the switch never
    /// turns hosting on.
    #[test]
    fn hosting_is_off_while_nobody_can_connect() {
        assert!(!hosting(true));
        assert!(!hosting(false));
    }
}
