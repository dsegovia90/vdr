//! Binding an endpoint, dialling a peer by id, accepting peers.

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use iroh::endpoint::{self as quic, VarInt};

use crate::{Key, KeyError, PeerId, Session};

/// The most streams of each kind a peer may have open at once: moq opens one per group,
/// so the carrier's default (100) would stall a busy session. moq-tokio 0.22's default.
const MAX_STREAMS: u32 = 10_000;

/// The connection's receive window: moq-tokio 0.22's default, and above moq-net's
/// smallest workable one.
const RECEIVE_WINDOW: u64 = 4 << 20;
const _: () = assert!(RECEIVE_WINDOW >= moq_net::transport::MIN_RECEIVE_WINDOW);

/// How an endpoint finds peers and gets through NATs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Rendezvous {
    /// n0's public relay servers and DNS lookup, as 0.11 used them: peers are found by id
    /// alone, NATs are punched, and the router is asked for a port.
    ///
    /// **Media can still go through n0's relays** when no direct path is found, as on
    /// 0.11. Nothing here stops that; [`Session::network_path`] and
    /// [`Endpoint::traffic`] are how it is seen.
    #[default]
    N0,
    /// No relays, no lookup, no port mapping: only peers dialled with a direct address,
    /// such as on one machine or a LAN. Touches no outside service.
    Local,
}

/// How to bind an [`Endpoint`].
#[derive(Clone, Debug)]
pub struct Options {
    /// Where the identity comes from.
    pub key: Key,
    pub rendezvous: Rendezvous,
    /// Accept sessions from peers. Off, the endpoint only dials and nobody can open a
    /// session to it (what an invisible observer wants).
    pub listen: bool,
    /// The moq versions offered and accepted, one ALPN each, most preferred first.
    pub versions: moq_net::Versions,
    /// Bind only this local address, rather than every interface on a random port.
    pub bind: Option<SocketAddr>,
    /// How long a silent peer is kept: both sides take the shorter of their two.
    pub idle_timeout: Duration,
}

impl Options {
    /// A throwaway identity on n0's rendezvous, dialling only, offering moq-lite-07.
    pub fn new() -> Self {
        Self {
            key: Key::Throwaway,
            rendezvous: Rendezvous::N0,
            listen: false,
            versions: moq_net::Versions::from(lite_07()),
            bind: None,
            idle_timeout: Duration::from_secs(10),
        }
    }
}

impl Default for Options {
    fn default() -> Self {
        Self::new()
    }
}

/// moq-lite-07, the version 0.12 speaks everywhere.
pub fn lite_07() -> moq_net::Version {
    "moq-lite-07".parse().expect("moq-net names moq-lite-07")
}

/// Why binding failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BindError {
    #[error(transparent)]
    Key(#[from] KeyError),
    #[error("no moq version to offer")]
    NoVersions,
    #[error("could not bind: {0}")]
    Bind(String),
}

/// Why a dial failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DialError {
    #[error("could not reach the peer: {0}")]
    Connect(String),
    /// The handshake failed: the peer refused, speaks no version we offer, or went away.
    #[error("the handshake with the peer failed: {0}")]
    Handshake(String),
}

/// Why an incoming session failed before it was a session.
#[derive(Debug, thiserror::Error)]
#[error("an incoming session failed: {0}")]
pub struct AcceptError(String);

/// A peer to dial: its id, and addresses to try directly besides what lookup finds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerAddr {
    pub id: PeerId,
    pub direct: Vec<SocketAddr>,
}

impl From<PeerId> for PeerAddr {
    fn from(id: PeerId) -> Self {
        Self { id, direct: Vec::new() }
    }
}

/// Bytes the endpoint has sent and received since it was bound, split by how they went.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Traffic {
    /// Straight to peers over IP.
    pub direct: u64,
    /// Through a rendezvous relay server.
    pub relayed: u64,
}

/// One bound endpoint: our identity on the network, dialling and accepting sessions.
///
/// Clones share it. Bind one per process and reuse it: the id is the key's.
#[derive(Clone, Debug)]
pub struct Endpoint {
    inner: iroh::Endpoint,
    alpns: Vec<Vec<u8>>,
    rendezvous: Rendezvous,
    idle: quic::IdleTimeout,
    /// The accept configuration of [`Incoming::session_with`], built once per window.
    held: Arc<Mutex<Option<(u64, quic::ServerConfig)>>>,
}

impl Endpoint {
    /// Binds an endpoint, reading or making its key.
    pub async fn bind(options: Options) -> Result<Self, BindError> {
        let secret = options.key.load()?;
        let alpns: Vec<Vec<u8>> = options.versions.alpns().iter().map(|alpn| alpn.as_bytes().to_vec()).collect();
        if alpns.is_empty() {
            return Err(BindError::NoVersions);
        }

        let idle = quic::IdleTimeout::try_from(options.idle_timeout).map_err(|err| BindError::Bind(err.to_string()))?;
        let transport = transport(idle, RECEIVE_WINDOW);

        let mut builder = match options.rendezvous {
            Rendezvous::N0 => iroh::Endpoint::builder(quic::presets::N0),
            Rendezvous::Local => iroh::Endpoint::builder(quic::presets::Minimal)
                .portmapper_config(quic::PortmapperConfig::Disabled),
        }
        .secret_key(secret)
        .transport_config(transport);
        if options.listen {
            builder = builder.alpns(alpns.clone());
        }
        if let Some(addr) = options.bind {
            builder = builder
                .clear_ip_transports()
                .bind_addr(addr)
                .map_err(|err| BindError::Bind(err.to_string()))?;
        }
        let inner = builder.bind().await.map_err(|err| BindError::Bind(err.to_string()))?;
        tracing::debug!(id = %inner.id().fmt_short(), listen = options.listen, "endpoint bound");
        Ok(Self {
            inner,
            alpns,
            rendezvous: options.rendezvous,
            idle,
            held: Arc::default(),
        })
    }

    /// Our id: what peers dial.
    pub fn id(&self) -> PeerId {
        PeerId(self.inner.id())
    }

    /// Our id with the local addresses we are bound on, for a peer that cannot look us up.
    pub fn addr(&self) -> PeerAddr {
        PeerAddr {
            id: self.id(),
            direct: self.inner.bound_sockets(),
        }
    }

    /// Waits until peers can find us by id alone: with [`Rendezvous::N0`], until a relay
    /// server holds a connection for us. At once with [`Rendezvous::Local`], where nobody
    /// finds us by id.
    ///
    /// A host or relay that has just started wants this before handing out its id: a
    /// dial that arrives first finds no address for it.
    pub async fn online(&self) {
        if self.rendezvous == Rendezvous::N0 {
            self.inner.online().await
        }
    }

    /// Opens a session to a peer, offering every version we were bound with.
    pub async fn dial(&self, to: impl Into<PeerAddr>) -> Result<Session, DialError> {
        let to = to.into();
        let mut addr = iroh::EndpointAddr::new(to.id.0);
        for direct in to.direct {
            addr = addr.with_ip_addr(direct);
        }
        let (first, rest) = self.alpns.split_first().expect("bind refuses an empty list");
        let options = quic::ConnectOptions::new().with_additional_alpns(rest.to_vec());
        let connecting = self
            .inner
            .connect_with_opts(addr, first, options)
            .await
            .map_err(|err| DialError::Connect(err.to_string()))?;
        let conn = connecting.await.map_err(|err| DialError::Handshake(err.to_string()))?;
        Ok(Session::new(conn))
    }

    /// The next peer knocking, or `None` once the endpoint is closed.
    ///
    /// Finish each with [`Incoming::session`] in a task of its own, so one slow handshake
    /// does not hold up the next peer.
    pub async fn accept(&self) -> Option<Incoming> {
        let incoming = self.inner.accept().await?;
        Some(Incoming {
            incoming,
            endpoint: self.clone(),
        })
    }

    /// The accept configuration granting a peer `window` bytes of connection credit.
    fn holding(&self, window: u64) -> Result<quic::ServerConfig, AcceptError> {
        let mut held = self.held.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some((_, config)) = held.as_ref().filter(|(at, _)| *at == window) {
            return Ok(config.clone());
        }
        let window = VarInt::from_u64(window).map_err(|err| AcceptError(err.to_string()))?;
        let config = self
            .inner
            .create_server_config_builder(self.alpns.clone())
            .set_transport_config(transport(self.idle, window.into_inner()))
            .build();
        *held = Some((window.into_inner(), config.clone()));
        Ok(config)
    }

    /// Bytes sent and received so far by every session, direct and relayed.
    ///
    /// Sample it twice and compare to tell which way traffic is going: the relay
    /// connection keeps a trickle of its own even while a direct path carries a call.
    pub fn traffic(&self) -> Traffic {
        let socket = &self.inner.metrics().socket;
        Traffic {
            direct: socket.send_ipv4.get() + socket.send_ipv6.get() + socket.recv_data_ipv4.get() + socket.recv_data_ipv6.get(),
            relayed: socket.send_relay.get() + socket.recv_data_relay.get(),
        }
    }

    /// Closes every session and stops listening.
    pub async fn close(&self) {
        self.inner.close().await
    }
}

/// A peer knocking, not yet a session.
pub struct Incoming {
    incoming: quic::Incoming,
    endpoint: Endpoint,
}

impl Incoming {
    /// Completes the handshake. Its ALPN is one of ours, or the carrier refused it.
    pub async fn session(self) -> Result<Session, AcceptError> {
        let accepting = self.incoming.accept().map_err(|err| AcceptError(err.to_string()))?;
        let conn = accepting.await.map_err(|err| AcceptError(err.to_string()))?;
        Ok(Session::new(conn))
    }

    /// Completes the handshake granting the peer only `window` bytes of connection credit,
    /// until the session's window is raised.
    ///
    /// For a server that admits a peer after reading its SETUP: credit cannot be taken
    /// back, so a peer granted the full window at the handshake could bank it and spend
    /// it after admission narrowed what it may send. moq-net raises the window when the
    /// server answers SETUP (`moq_net::Server::with_receive_window`, applied through the
    /// session's `set_limits`); hold back [`moq_net::transport::SETUP_RECEIVE_WINDOW`],
    /// which fits SETUP and one in-band AUTH.
    pub async fn session_with(self, window: u64) -> Result<Session, AcceptError> {
        let config = self.endpoint.holding(window)?;
        let accepting = self.incoming.accept_with(Arc::new(config)).map_err(|err| AcceptError(err.to_string()))?;
        let conn = accepting.await.map_err(|err| AcceptError(err.to_string()))?;
        Ok(Session::new(conn))
    }

    /// Turns the peer away without a handshake.
    pub fn refuse(self) {
        self.incoming.refuse()
    }
}

/// The transport settings every session of an endpoint runs with, granting `window` bytes
/// of connection credit at the handshake.
fn transport(idle: quic::IdleTimeout, window: u64) -> quic::QuicTransportConfig {
    quic::QuicTransportConfig::builder()
        .max_concurrent_bidi_streams(VarInt::from_u32(MAX_STREAMS))
        .max_concurrent_uni_streams(VarInt::from_u32(MAX_STREAMS))
        .receive_window(VarInt::from_u64(window).expect("checked by the caller or a few MiB"))
        .max_idle_timeout(Some(idle))
        .build()
}
