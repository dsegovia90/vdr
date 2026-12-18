//! The relay vdr rooms meet on: moq-relay, embedded as its own documentation shows, with
//! a peer-to-peer listener beside its QUIC, WebTransport and WebSocket ones.
//!
//! # Why a relay of our own
//!
//! Someone who relays for others usually has no DNS name and no forwarded port, so a
//! room must be reachable by the relay's key alone (`iroh://<relay-id>/<room>`).
//! moq-relay dropped its iroh transport in 0.22, and the project chose to embed the
//! current relay rather than stay on an old one, so every path speaks the newest
//! protocol. The peer-to-peer carrier is `vdr-p2p`, the same crate the app dials and
//! accepts with: changing carriers is a change there, not here.
//!
//! # One admission, whichever way a session came
//!
//! A session that arrives over the peer-to-peer listener is read up to its SETUP by
//! moq-tokio's custom-transport accept (the hook our patched moq-tokio carries), which
//! yields the same `moq_tokio::server::Request` the relay's own listeners yield. It is
//! then served by `moq_relay::Connection`, the relay's own per-session code, with the
//! relay's cluster, auth, shutdown and session table. So the auth server or public
//! prefixes, tokens, limits, routing, stats and the drain are exactly the relay's.
//! What differs, and why, is in [`listener`].

pub mod cli;
pub mod listener;

pub use listener::Listener;
