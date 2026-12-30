//! Sessions over a transport moq-tokio does not run itself.
//!
//! An application with a transport of its own, such as a peer-to-peer link or a tunnel,
//! implements [`moq_net::transport::poll`] for it. Handing those sessions to moq-net directly
//! gives up what moq-tokio builds on top: the reconnect loop and its
//! [`Monitor`](crate::connection::Monitor), bandwidth estimates that outlive a session, GOAWAY
//! handover, and the [`Request`] a server authorizes. This module puts such a transport under
//! them instead.
//!
//! - Dialing: [`Client::with_dialer`](crate::Client::with_dialer) sends one URL scheme to a
//!   [`Dialer`]. Every attempt to reach a URL of that scheme becomes a [`Dial`] on the
//!   [`Dials`], which the application answers with a connected session or refuses. The MoQ
//!   handshake, redials, and GOAWAY handling then run as they do over a socket.
//! - Accepting: [`accept`] reads SETUP on a session the application accepted, returning the
//!   same [`Request`] the built-in listeners yield.
//!
//! Both sides report [`Transport::Custom`](crate::Transport::Custom).

use futures::{
	StreamExt,
	channel::{mpsc, oneshot},
	future::BoxFuture,
};
use url::Url;

use crate::server::Request;

/// The MoQ handshake over an answered dial's session, given the client the attempt presents.
pub(crate) type Connect =
	Box<dyn FnOnce(moq_net::Client) -> BoxFuture<'static, Result<moq_net::Session, moq_net::Error>> + Send>;

/// Where a [`Client`](crate::Client) dials the URLs of one scheme, in place of a socket.
///
/// Register it with [`Client::with_dialer`](crate::Client::with_dialer); clones send into the
/// same [`Dials`].
#[derive(Clone, Debug)]
pub struct Dialer {
	dials: mpsc::UnboundedSender<Dial>,
}

impl Dialer {
	/// A dialer, and the dials made through it.
	pub fn new() -> (Self, Dials) {
		let (dials, received) = mpsc::unbounded();
		(Self { dials }, Dials { received })
	}

	/// Whether every [`Dials`] is gone, so no dial made here can ever be answered.
	pub(crate) fn is_closed(&self) -> bool {
		self.dials.is_closed()
	}

	/// Hand a dial to `url` offering `versions` to the application, and wait for its answer.
	pub(crate) async fn dial(&self, url: Url, versions: moq_net::Versions) -> crate::Result<Connect> {
		let refused = || std::io::Error::from(std::io::ErrorKind::ConnectionRefused);
		let (reply, answer) = oneshot::channel();
		self.dials
			.unbounded_send(Dial { url, versions, reply })
			.map_err(|_| refused())?;
		match answer.await {
			Ok(Ok(connect)) => Ok(connect),
			Ok(Err(err)) => Err(err.into()),
			Err(_) => Err(refused().into()),
		}
	}
}

/// Every dial made through a [`Dialer`], in the order they were made.
#[derive(Debug)]
pub struct Dials {
	received: mpsc::UnboundedReceiver<Dial>,
}

impl Dials {
	/// The next dial, or `None` once every [`Dialer`] clone is gone.
	///
	/// Answer each in a task of its own: a connection's attempts wait on their own answer
	/// only, so one slow dial holds up nothing else.
	pub async fn next(&mut self) -> Option<Dial> {
		self.received.next().await
	}
}

/// One attempt to reach a URL, waiting for the application's answer: [`connect`](Self::connect)
/// with a session, [`refuse`](Self::refuse) with why not. Dropping it refuses it, as a closed
/// port would.
///
/// The attempt runs under the connection's timeout: one that gives up first drops the answer,
/// closing the session it carried.
pub struct Dial {
	url: Url,
	versions: moq_net::Versions,
	reply: oneshot::Sender<std::io::Result<Connect>>,
}

impl Dial {
	/// The URL dialed, credentials included.
	pub fn url(&self) -> &Url {
		&self.url
	}

	/// The versions the client offers, most preferred first: what a transport that negotiates
	/// an application protocol offers as its ALPNs ([`moq_net::Versions::alpns`]).
	pub fn versions(&self) -> &moq_net::Versions {
		&self.versions
	}

	/// Answer with a connected session. The client runs the MoQ handshake over it, carrying
	/// the URL's path and query in SETUP unless the session reports a request URI of its own
	/// ([`moq_net::transport::Address`]).
	pub fn connect<S: moq_net::transport::poll::Boxable + 'static>(self, session: S) {
		let connect: Connect =
			Box::new(move |moq| Box::pin(async move { crate::client::connect_session(&moq, session).await }));
		// A client that gave up drops its receiver, and with it the session.
		let _ = self.reply.send(Ok(connect));
	}

	/// Answer that the peer could not be reached. The attempt fails with
	/// [`Error::Io`](crate::Error::Io), which the connection retries like any transport
	/// failure.
	pub fn refuse(self, err: std::io::Error) {
		let _ = self.reply.send(Err(err));
	}
}

impl std::fmt::Debug for Dial {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		// The URL can carry a credential in its query.
		f.debug_struct("Dial")
			.field("url", &crate::RedactedUrl::new(&self.url))
			.finish_non_exhaustive()
	}
}

/// The MoQ policy and connection facts [`accept`] reads a session's SETUP with.
#[non_exhaustive]
pub struct Options {
	pub(crate) server: moq_net::Server,
	pub(crate) active: crate::server::Admitted,
	/// What the transport knows about the link, reported by the [`Request`]'s accessors.
	pub link: crate::server::Link,
}

impl Options {
	/// Accept with `server`'s versions, extensions, and deadline
	/// ([`crate::listen::Config::server`] builds the one a configured listener uses), holding
	/// `active` until the session ends.
	pub fn new(server: moq_net::Server, active: crate::server::Admitted) -> Self {
		Self {
			server,
			active,
			link: Default::default(),
		}
	}
}

/// Read SETUP on a session the application accepted itself, returning the request to authorize
/// as the built-in listeners do.
///
/// The accept deadline ([`moq_net::Server::with_timeout`]) runs from this call: bound the
/// transport's own handshake before it. The request has no [`url`](Request::url): its
/// [`path`](Request::path) and [`query`](Request::query) are the ones SETUP carries, which a
/// client sends over a session reporting [`Address::Setup`](moq_net::transport::Address::Setup).
pub async fn accept<S: moq_net::transport::poll::Boxable + 'static>(
	session: S,
	options: Options,
) -> crate::Result<Request> {
	crate::runtime::scope(async move {
		let Options { server, active, link } = options;
		let deadline = server.deadline(kio::clock::now());
		let incoming = crate::server::Incoming {
			transport: crate::Transport::Custom,
			url: None,
			link,
			authority: None,
			identity: None,
			deadline,
			active,
		};
		Request::accept(&server, session, crate::server::Under::Opaque, incoming).await
	})
	.await
}
