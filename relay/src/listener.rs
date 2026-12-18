//! The peer-to-peer listener: sessions accepted on a `vdr-p2p` endpoint, served by the
//! relay's own connection code.
//!
//! Each peer is taken through three steps, the same three the relay's WebSocket path
//! takes with its own transport: the carrier's handshake, moq-tokio's accept (SETUP
//! read, under the relay's `listen.timeout` and holding the relay's admission guard, so
//! a drain waits for it), then `moq_relay::Connection` with the relay's cluster, auth,
//! shutdown and session table. Nothing here decides who may join.
//!
//! # Where a peer-to-peer session is not a QUIC one
//!
//! Deliberate, and each read in moq-relay 0.22.3 or our patched moq-tokio:
//!
//! - **The auth server is told `"transport": "unknown"`.** moq-tokio names these
//!   sessions `custom`, and the relay maps every transport it does not know to
//!   `moq_auth::Transport::Unknown` (`auth.rs`, `fn transport`). `moq auth serve`
//!   decides nothing by transport, so tokens and public prefixes behave as over QUIC.
//!   An auth server of one's own that allows only named transports refuses these.
//! - **No remote address**, since the carrier gives none: an auth server's
//!   per-address session cap does not count them. The ALPN is reported.
//! - **A grant that caps a bitrate is refused**, at admission or when a re-check
//!   brings one, with the relay's "unenforced" refusal. The relay holds a session to a
//!   cap through the QUIC connection's pacer, which only its own QUIC listener has
//!   (`incoming.rs`, `Incoming::pacer`); every other transport it serves refuses a
//!   capped grant the same way rather than serve past it. Our carrier has no pacer.
//! - **The relay's `[quic]` windows and stream count do not apply**: the carrier's are
//!   `vdr-p2p`'s (4 MiB, 10 000 streams, which are the relay's defaults). Only the
//!   receive window the session opens to at admission is the relay's
//!   (`[quic] receive_window`, or `[limits.peer.quic]` for a cluster peer).
//! - **Credit before admission is held back**: the handshake grants
//!   `moq_net::transport::SETUP_RECEIVE_WINDOW`, enough for SETUP and one in-band AUTH,
//!   and moq-net opens the full window once the relay admits the session, as the relay
//!   does over QUIC.

use std::{num::NonZeroU64, sync::Arc, time::Duration};

use anyhow::Context as _;
use moq_net::transport::poll::Session as _;
use moq_relay::{Connection, Relay, auth::Auth, cluster::Cluster, session::Registry, shutdown::Observer};
use moq_tokio::custom;

/// How long a peer's carrier handshake may take when the relay sets no
/// `listen.timeout`: the carrier's own idle timeout would end a silent one about then.
const HANDSHAKE: Duration = Duration::from_secs(10);

/// How the listener's endpoint finds peers and is found.
#[derive(Clone, Debug)]
pub struct Options {
    /// The relay's identity on the peer-to-peer network: what `iroh://<id>/<room>` names.
    pub key: vdr_p2p::Key,
    pub rendezvous: vdr_p2p::Rendezvous,
    /// One local address rather than every interface on a random port.
    pub bind: Option<std::net::SocketAddr>,
}

/// A peer-to-peer endpoint bound with the relay's versions, and the relay's handles that
/// serve what it accepts.
pub struct Listener {
    endpoint: vdr_p2p::Endpoint,
    cluster: Cluster,
    auth: Auth,
    shutdown: Observer,
    sessions: Registry,
    server: moq_net::Server,
    handshake: Duration,
}

impl Listener {
    /// Binds the endpoint for `relay`, before it runs: the relay's accessors borrow, and
    /// `Relay::run` consumes it.
    ///
    /// Accepts the versions the relay's `[listen]` offers, one ALPN each, so a client
    /// reaches the same protocols over either listener.
    pub async fn bind(relay: &Relay, options: Options) -> anyhow::Result<Self> {
        let config = relay.config();
        let window = NonZeroU64::new(config.quic.resolve().receive_window).context("[quic] receive_window is zero")?;
        // Opened when the relay answers SETUP; the endpoint grants less until then.
        let server = config.listen.server()?.with_receive_window(window);
        let handshake = config.listen.resolved_timeout()?.unwrap_or(HANDSHAKE);

        let mut bind = vdr_p2p::Options::new();
        bind.key = options.key;
        bind.rendezvous = options.rendezvous;
        bind.bind = options.bind;
        bind.listen = true;
        bind.versions = config.listen.versions();
        let endpoint = vdr_p2p::Endpoint::bind(bind).await.context("could not bind the peer-to-peer endpoint")?;

        Ok(Self {
            endpoint,
            cluster: relay.cluster().clone(),
            auth: relay.auth().clone(),
            shutdown: relay.shutdown().clone(),
            sessions: relay.sessions().clone(),
            server,
            handshake,
        })
    }

    /// The relay's id: what `iroh://<id>/<room>` links name.
    pub fn id(&self) -> vdr_p2p::PeerId {
        self.endpoint.id()
    }

    /// The id with the local addresses bound, for a peer that cannot look the relay up.
    pub fn addr(&self) -> vdr_p2p::PeerAddr {
        self.endpoint.addr()
    }

    /// The endpoint, to close once the relay has drained.
    pub fn endpoint(&self) -> &vdr_p2p::Endpoint {
        &self.endpoint
    }

    /// Serves every peer that opens a session, until the endpoint is closed.
    ///
    /// Start it once the relay is serving (`Relay::ready`): the relay admits nothing
    /// before `run` drives its cluster. A peer arriving during a drain is served and told
    /// to go at once with the time left, as the relay's own listeners do; once the drain
    /// has emptied and the relay's admission closed, a peer is turned away at the door.
    pub async fn serve(self) {
        let this = Arc::new(self);
        while let Some(incoming) = this.endpoint.accept().await {
            let Some(active) = this.shutdown.admission().enter() else {
                tracing::debug!("turned a peer away: the relay is draining");
                incoming.refuse();
                continue;
            };
            let this = this.clone();
            tokio::spawn(async move { this.take(incoming, active).await });
        }
    }

    /// One peer, from its carrier handshake to the end of its session.
    async fn take(&self, incoming: vdr_p2p::Incoming, active: moq_tokio::server::Admitted) {
        let accepted = async {
            let session = tokio::time::timeout(self.handshake, incoming.session_with(moq_net::transport::SETUP_RECEIVE_WINDOW))
                .await
                .map_err(|_| anyhow::anyhow!("the carrier's handshake took over {:?}", self.handshake))??;
            let peer = session.peer();
            let alpn = session.protocol().map(str::to_owned);
            tracing::debug!(peer = %peer.short(), "a peer reached us");
            let mut options = custom::Options::new(self.server.clone(), active);
            options.link.alpn = alpn;
            anyhow::Ok(custom::accept(session, options).await?)
        };
        // Bounded like the relay's own WebSocket accept: no handshake outlives the drain.
        let request = match self.shutdown.until_deadline(accepted).await {
            Some(Ok(request)) => request,
            Some(Err(err)) => return tracing::debug!(%err, "a peer's session did not start"),
            None => return,
        };
        Connection::new(request, self.cluster.clone(), self.auth.clone())
            .with_id(self.cluster.next_connection_id())
            .with_shutdown(self.shutdown.clone())
            .with_sessions(self.sessions.clone())
            .run()
            .await;
    }
}
