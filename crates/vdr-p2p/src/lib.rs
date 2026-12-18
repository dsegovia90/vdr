//! Peer-to-peer sessions for vdr: moq-net's transport over a connection to an endpoint
//! dialled by its public key.
//!
//! # Why this crate is one seam
//!
//! The project's bet is that a participant can carry the call for others, and people who
//! do have no DNS name and no forwarded port. So every session that is not to a server on
//! the open internet depends on peer-to-peer reachability: finding a peer by its key,
//! punching through NATs. iroh does that today. It need not for ever (moq's author is
//! building a transport of his own), so the carrier is kept behind this crate alone, used
//! the same way by the app and by our relay:
//!
//! - [`Endpoint`]: bind (with a key file), [`dial`](Endpoint::dial) a [`PeerId`],
//!   [`accept`](Endpoint::accept) peers.
//! - [`Session`]: moq-net's `transport::poll::Session`, handed to `moq_net::Client` or
//!   `moq_net::Server` like any other transport.
//!
//! No iroh type appears in that surface. Changing carriers means rewriting this crate,
//! keeping the key file's format (or migrating it) so ids people were given survive.
//!
//! # What the carrier cannot do
//!
//! Stated here because moq-net's traits allow for more:
//! - No send groups: streams are ranked by their own priority only.
//! - No acknowledgment offsets and no RESET_STREAM_AT, so a reset never keeps a prefix
//!   (`reliable_reset` is false and `reset_at` is a plain reset).
//! - Flow-control credit returns as bytes are read, so receive streams are leased
//!   through moq-net's `Buffered` and nothing is evicted; no receive window is reported,
//!   so moq-net never pauses a stream to push back.
//! - No liveness probing reported, and no probe target for the sender.
//!
//! # n0's relays
//!
//! With [`Rendezvous::N0`] (the default, as in 0.11) a session whose hole punch fails is
//! carried through n0's public relay servers, media included. The project's rule is that
//! media never goes that way; this crate does not enforce it yet. It shows it:
//! [`Session::network_path`] per session, [`Endpoint::traffic`] per endpoint. Every such
//! session starts on the relay and moves to a direct path once a hole punch succeeds, so
//! enforcing the rule means holding media back until the path is direct, not refusing
//! the session.
//!
//! # Failing to connect
//!
//! A peer that does not listen, or shares no moq version with us, does not refuse the
//! dial: the attempt times out after the idle timeout. A host's refusal after the
//! handshake (a wrong door, a bad token) does arrive, with its code, as the session's
//! end.

mod endpoint;
mod key;
mod session;

pub use endpoint::{
    AcceptError, BindError, DialError, Endpoint, Incoming, Options, PeerAddr, Rendezvous, Traffic, lite_07,
};
pub use key::{InvalidPeerId, Key, KeyError, PeerId};
pub use session::{Error, NetworkPath, RecvStream, SendStream, Session};
