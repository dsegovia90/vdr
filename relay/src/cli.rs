//! The command line: moq-relay's whole flag surface and config file, flattened in as
//! upstream documents for an embedder, plus the few flags of the peer-to-peer listener.
//!
//! The listener's settings are flags (and environment variables), not a table in the
//! config file: the relay reads its file itself and refuses any key it does not know,
//! so the file stays exactly upstream's format and an operator's existing one works.

use std::{ffi::OsString, net::SocketAddr, path::PathBuf};

/// The relay vdr rooms meet on: moq-relay, with a peer-to-peer listener that serves
/// iroh://<relay-id>/<room> links. Every moq-relay flag and config key works as
/// documented for moq-relay.
//
// The lines above are the `--help` text, not documentation.
#[derive(usage_rs::Cli, Clone, Debug)]
#[usage(unknown_flags = "error", args_override_self = false)]
#[usage(name = "vdr-relay", version = env!("CARGO_PKG_VERSION"))]
#[usage(settings, unknown_env(prefix = "MOQ_"))]
struct Cli {
    #[usage(flatten)]
    relay: moq_relay::Config,

    #[usage(flatten)]
    p2p: P2p,
}

/// The peer-to-peer listener's settings.
#[derive(usage_rs::Args, Clone, Debug, Default)]
#[usage(unknown_flags = "error", args_override_self = false)]
pub struct P2p {
    /// Listen for peer-to-peer sessions, with the identity in this key file (64 hex
    /// characters, as the app's identity file). Created when missing, private (0600);
    /// refused when others can read it. Its id is printed on stdout at start. Unset, no
    /// peer-to-peer listener runs.
    #[usage(long = "p2p-key", env = "VDR_RELAY_P2P_KEY")]
    #[usage(value_hint = usage_rs::ValueHint::FilePath)]
    pub key: Option<PathBuf>,

    /// Find peers only at direct addresses: no rendezvous servers, no lookup by id, no
    /// port mapping. For a test on one machine or a LAN; clients must be given the
    /// address.
    #[usage(long = "p2p-local", env = "VDR_RELAY_P2P_LOCAL", bool_value)]
    pub local: bool,

    /// Bind the peer-to-peer listener to this address, rather than every interface on a
    /// random port.
    #[usage(long = "p2p-bind", env = "VDR_RELAY_P2P_BIND")]
    pub bind: Option<SocketAddr>,
}

impl P2p {
    /// The listener's options, or `None` when it is off.
    pub fn options(&self) -> Option<crate::listener::Options> {
        let key = self.key.clone()?;
        Some(crate::listener::Options {
            key: vdr_p2p::Key::File(key),
            rendezvous: if self.local { vdr_p2p::Rendezvous::Local } else { vdr_p2p::Rendezvous::N0 },
            bind: self.bind,
        })
    }
}

/// What a command line asks for.
#[derive(Debug)]
pub enum Parsed {
    /// Run the relay with this configuration and listener.
    Run(Box<moq_relay::Config>, P2p),
    /// Print this to stdout and exit 0: `--help` or `--version`.
    Answer(String),
}

/// Parses `args` (the program name first), merging the relay's config file and
/// environment as moq-relay does, without touching the logger.
pub fn parse<I, T>(args: I) -> anyhow::Result<Parsed>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let argv: Vec<&std::ffi::OsStr> = args.iter().skip(1).map(OsString::as_os_str).collect();
    let (cli, layer) = match Cli::parse_from_with_settings(&argv) {
        Ok(parsed) => parsed,
        Err(err) => {
            let answer = moq_tokio::cli::answer(Cli::spec(), Cli::command(), &argv, err);
            if answer.is_question() {
                return Ok(Parsed::Answer(answer.message().to_string()));
            }
            anyhow::bail!("{}", answer.message());
        }
    };
    let Cli { mut relay, p2p } = cli;
    relay.merge(&layer)?;
    // The stand-in that upstream's binary becomes for a socket handoff is private to
    // its `main`, and a second process with this key would be a second endpoint with
    // the same id while the first still serves.
    anyhow::ensure!(!relay.handoff.supervise, "vdr-relay does not run as a handoff stand-in (handoff.supervise)");
    anyhow::ensure!(
        relay.handoff.socket.is_none() || p2p.key.is_none(),
        "a socket handoff and the peer-to-peer listener do not go together: the next relay would bind the same id while this one serves"
    );
    Ok(Parsed::Run(Box::new(relay), p2p))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> (moq_relay::Config, P2p) {
        let args = std::iter::once("vdr-relay").chain(args.iter().copied());
        match parse(args).expect("parses") {
            Parsed::Run(config, p2p) => (*config, p2p),
            Parsed::Answer(answer) => panic!("an answer: {answer}"),
        }
    }

    /// The relay's own flags and ours share one command line.
    #[test]
    fn the_relays_flags_and_ours_parse_together() {
        let (config, p2p) = run(&["--listen", "127.0.0.1:4443", "--auth-public", "", "--p2p-key", "/tmp/k", "--p2p-local"]);
        assert_eq!(config.listen.bind.map(|bind| bind.to_string()).as_deref(), Some("127.0.0.1:4443"));
        assert_eq!(p2p.key.as_deref(), Some(std::path::Path::new("/tmp/k")));
        let options = p2p.options().expect("on");
        assert_eq!(options.rendezvous, vdr_p2p::Rendezvous::Local);
        assert_eq!(options.key, vdr_p2p::Key::File("/tmp/k".into()));
    }

    #[test]
    fn without_a_key_there_is_no_listener() {
        let (_, p2p) = run(&["--auth-public", ""]);
        assert!(p2p.options().is_none());
    }

    /// The config file is upstream's: a table of ours in it is refused by the relay.
    #[test]
    fn the_config_file_is_upstreams() {
        let dir = std::env::temp_dir().join(format!("vdr-relay-cli-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("relay.toml");
        std::fs::write(&file, "[listen]\nbind = \"127.0.0.1:4443\"\n[auth]\npublic = \"\"\n").unwrap();
        let (config, _) = run(&[file.to_str().unwrap()]);
        assert_eq!(config.listen.bind.map(|bind| bind.to_string()).as_deref(), Some("127.0.0.1:4443"));
        std::fs::write(&file, "[auth]\npublic = \"\"\n[p2p]\nkey = \"k\"\n").unwrap();
        assert!(parse(["vdr-relay", file.to_str().unwrap()]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The development config this crate ships (`just vdr-relay`) is one the relay takes.
    #[test]
    fn the_localhost_config_loads() {
        let file = concat!(env!("CARGO_MANIFEST_DIR"), "/localhost.toml");
        let (config, _) = run(&[file, "--p2p-key", "/tmp/k"]);
        assert!(config.auth.public_grant().is_some());
        assert!(config.web.http.listen.is_some());
    }

    #[test]
    fn help_and_version_are_answers() {
        for flag in ["--help", "--version"] {
            assert!(matches!(parse(["vdr-relay", flag]), Ok(Parsed::Answer(_))), "{flag}");
        }
        let Ok(Parsed::Answer(help)) = parse(["vdr-relay", "--help"]) else { unreachable!() };
        assert!(help.contains("--p2p-key") && help.contains("--auth-public"), "{help}");
    }

    #[test]
    fn a_handoff_stand_in_is_refused() {
        assert!(parse(["vdr-relay", "--auth-public", "", "--handoff-supervise"]).is_err());
    }
}
