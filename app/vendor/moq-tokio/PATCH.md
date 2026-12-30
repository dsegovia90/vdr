# vid's patch to moq-tokio 0.22.6

moq-tokio 0.22.6 from crates.io (upstream commit `0a6b1ef`, `rs/moq-tokio`),
MIT OR Apache-2.0, vendored unchanged in its own commit. The published package
carries no licence files, so that commit adds upstream's `LICENSE-MIT` and
`LICENSE-APACHE` from the repository root. `Cargo.toml` is the published
(normalised) one, untouched. The patch is a separate commit, and is exactly the
diff offered upstream: no vid names in it.

## What it adds: sessions over a transport moq-tokio does not run

0.22 dropped moq-tokio's iroh backend, and its migration guide says to
implement `moq_net::transport::poll` for a custom transport and hand it to
moq-net directly. Doing that loses everything moq-tokio builds above the
transport: the reconnect loop, `Monitor`/`Phase`, `connects()`, the bandwidth
estimates that outlive a session, GOAWAY handover, and the `server::Request`
(path, query, reject) a server authorizes. vid's peer-to-peer sessions
(`crates/vdr-p2p`) are such a transport, and rebuilding all of that on
`moq_net::Reconnect` was the alternative.

moq-tokio already has the hook, private: a `#[cfg(test)]` dialer on `Client`
(`client.rs`) and a `test-support` in-memory network (`sim.rs`) that replace
the transport under an unchanged connection loop. The patch makes one public,
in the shape of `sim.rs` (a handle and the dials made through it, rather than
a callback) and of `websocket::accept` (an application hands in what it
accepted and gets a `Request`):

- `custom::Dialer::new()` gives a `Dialer` and its `Dials`.
  `Client::with_dialer(scheme, dialer)` sends every URL of that scheme there:
  each attempt is a `custom::Dial` (URL, versions) the application answers
  with `connect(session)` or `refuse(io::Error)`; dropping it refuses it.
  moq-tokio then runs the MoQ handshake (URL path and query in SETUP), the
  timeout, backoff and GOAWAY as over a socket. A scheme whose `Dials` is gone
  counts as undialable (`Client::dialable` answers `Error::Undialable`,
  which is never retried), so the loop stops instead of retrying.
- `custom::accept(session, custom::Options::new(server, admitted))` reads
  SETUP on an accepted session and returns a `server::Request`, under the
  server's accept deadline and admission guard.
- `Transport::Custom` reports such sessions (`"custom"` in logs).
- `server::Under::Opaque`, which existed for tests, is now what a custom
  session runs on: `with_quic_limits` applies only `receive_window` there.
- A `CHANGELOG.md` entry, and `tests/integration/custom.rs` over moq-net's
  in-memory link: dial, path and query, redial through the application,
  refusal, a refused dial, dropped `Dials`.

Nothing else moves: no existing signature, default or behaviour changes.

## Tested

- `tests/integration/custom.rs` (4 tests) passes on 0.22.6, run from a copy of this
  folder with its `main.rs` cut down to that module: the published package
  omits dev-dependencies the other integration tests and the unit tests need
  (`test_env`, `moq_shaper`, kio's test feature), so those were not run.
- `crates/vdr-p2p/tests/moq_tokio.rs`: the same hook over real peer-to-peer
  sessions on loopback.

## Rebased from 0.22.3

Most of it applied as it was. `client.rs` moved: `Client::new` now
forwards to `client::Config::init`, which builds the client (so `dialers`
is initialised there); `Client::reaches(&Url) -> bool` became the public
`Client::dialable(&Url) -> Result`, so a closed `Dials` now answers
`Error::Undialable` (the `a_dropped_dials_refuses_at_once` test was changed
to expect it, where it expected `ConnectionRefused`); and an attempt's
`moq_net::Client` already carries its URL and credential, so the dial no
longer sets the URL itself. `server.rs`, `transport.rs` and `lib.rs`
applied unchanged.

## Dropping it

When a moq-tokio release carries this hook (or another public way to do the
same), delete this folder and the `[patch.crates-io]` entry in
`app/Cargo.toml`, relax the `=0.22.6` pins back to the minor version, and
adjust call sites to the released names. Until then, every moq-tokio bump means
re-vendoring the new version and re-applying the diff
(`git diff` of this folder between its two commits).
