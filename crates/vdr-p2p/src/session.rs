//! A peer-to-peer connection as moq-net's poll transport.
//!
//! The carrier's session operations are futures that borrow the connection, so each one
//! that can wait runs as a boxed future on a clone of it, held in a [`kio::Bridge`] that
//! every caller parked on that operation shares. Streams are polled directly.
//!
//! Written against moq-net 0.22's `transport::poll` traits. moq-tokio carried an iroh
//! adapter of its own until it dropped iroh; this one is new code, shaped by that one's
//! receive side, which still fits the traits.

use std::{
    future::Future,
    pin::Pin,
    sync::Mutex,
    task::{Poll, ready},
};

use bytes::Bytes;
use iroh::endpoint::{self as quic, ConnectionError, VarInt};
use moq_net::transport::{self as moq, poll};

use crate::PeerId;

/// One session operation that may wait, shared by every caller parked on it.
type Op<T> = kio::Bridge<Option<Pin<Box<dyn Future<Output = T> + Send>>>>;

/// Polls `op`, starting it with `start` when none is in flight.
///
/// Whoever polls when it completes takes the result; the others are woken and start the
/// next one, as a fresh call of the carrier's own method would.
fn poll_op<T, F>(op: &Op<T>, waiter: &kio::Waiter, start: impl FnOnce() -> F) -> Poll<T>
where
    F: Future<Output = T> + Send + 'static,
{
    op.poll(waiter, |slot, cx| {
        let future = slot.get_or_insert_with(|| Box::pin(start()));
        let out = ready!(future.as_mut().poll(cx));
        *slot = None;
        Poll::Ready(out)
    })
}

fn op<T>() -> Op<T> {
    kio::Bridge::new(None)
}

/// A failure of a session or one of its streams.
///
/// Carries the peer's session close code and reason, and a stream's stop or reset code,
/// as raw QUIC sends them, so moq-net reads a refusal as a refusal (a host's
/// `unauthorized` is not a dropped connection to be redialled).
#[derive(Clone, Debug, thiserror::Error)]
#[error(transparent)]
pub struct Error(Failure);

#[derive(Clone, Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Connection(ConnectionError),
    #[error("stream stopped by the peer with code {0}")]
    Stopped(VarInt),
    #[error("stream reset by the peer with code {0}")]
    Reset(VarInt),
    #[error("the stream is already finished or reset")]
    ClosedStream,
    #[error("0-RTT data was rejected")]
    ZeroRtt,
    #[error("datagram not sent: {0}")]
    Datagram(String),
}

impl From<ConnectionError> for Error {
    fn from(err: ConnectionError) -> Self {
        Self(Failure::Connection(err))
    }
}

impl From<quic::WriteError> for Error {
    fn from(err: quic::WriteError) -> Self {
        Self(match err {
            quic::WriteError::Stopped(code) => Failure::Stopped(code),
            quic::WriteError::ConnectionLost(err) => Failure::Connection(err),
            quic::WriteError::ClosedStream => Failure::ClosedStream,
            quic::WriteError::ZeroRttRejected => Failure::ZeroRtt,
        })
    }
}

impl From<quic::ReadError> for Error {
    fn from(err: quic::ReadError) -> Self {
        Self(match err {
            quic::ReadError::Reset(code) => Failure::Reset(code),
            quic::ReadError::ConnectionLost(err) => Failure::Connection(err),
            quic::ReadError::ClosedStream => Failure::ClosedStream,
            quic::ReadError::ZeroRttRejected => Failure::ZeroRtt,
        })
    }
}

impl From<quic::StoppedError> for Error {
    fn from(err: quic::StoppedError) -> Self {
        Self(match err {
            quic::StoppedError::ConnectionLost(err) => Failure::Connection(err),
            quic::StoppedError::ZeroRttRejected => Failure::ZeroRtt,
        })
    }
}

impl From<quic::SendDatagramError> for Error {
    fn from(err: quic::SendDatagramError) -> Self {
        Self(match err {
            quic::SendDatagramError::ConnectionLost(err) => Failure::Connection(err),
            err => Failure::Datagram(err.to_string()),
        })
    }
}

/// An application code the moq registries can hold: they are u32, QUIC's are 62 bits.
fn code(code: VarInt) -> Option<u32> {
    u32::try_from(code.into_inner()).ok()
}

impl moq::Error for Error {
    fn close_kind(&self) -> moq::CloseKind {
        match &self.0 {
            Failure::Connection(ConnectionError::TimedOut) => moq::CloseKind::IdleTimeout,
            Failure::Connection(ConnectionError::LocallyClosed) => moq::CloseKind::Closed,
            _ => moq::CloseKind::Transport,
        }
    }

    fn session_error(&self) -> Option<(u32, String)> {
        match &self.0 {
            Failure::Connection(ConnectionError::ApplicationClosed(close)) => {
                Some((code(close.error_code)?, String::from_utf8_lossy(&close.reason).into_owned()))
            }
            _ => None,
        }
    }

    fn stream_error(&self) -> Option<u32> {
        match &self.0 {
            Failure::Stopped(c) | Failure::Reset(c) => code(*c),
            _ => None,
        }
    }
}

/// Which way a session's packets go right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkPath {
    /// Straight to the peer over IP, after hole punching or on a LAN.
    Direct,
    /// Through a rendezvous relay server (n0's, by default).
    Relayed,
    /// No path is selected: the connection is starting or ending.
    Unknown,
}

/// A peer-to-peer session: moq-net's [`poll::Session`], [`Boxable`](poll::Boxable), so it
/// goes straight to `moq_net::Client::connect` or `moq_net::Server::handshake`.
///
/// Pass an `Arc<Session>` to keep a handle for [`peer`](Self::peer),
/// [`network_path`](Self::network_path) or closing it.
pub struct Session {
    conn: quic::Connection,
    peer: PeerId,
    accept_uni: Op<Result<quic::RecvStream, ConnectionError>>,
    accept_bi: Op<Result<(quic::SendStream, quic::RecvStream), ConnectionError>>,
    open_uni: Op<Result<quic::SendStream, ConnectionError>>,
    open_bi: Op<Result<(quic::SendStream, quic::RecvStream), ConnectionError>>,
    datagram: Op<Result<Bytes, ConnectionError>>,
    closed: Op<ConnectionError>,
    wire: moq::Wire,
}

impl Session {
    pub(crate) fn new(conn: quic::Connection) -> Self {
        Self {
            peer: PeerId(conn.remote_id()),
            wire: moq::Wire::from_source(Counts(conn.weak_handle())),
            conn,
            accept_uni: op(),
            accept_bi: op(),
            open_uni: op(),
            open_bi: op(),
            datagram: op(),
            closed: op(),
        }
    }

    /// Who is on the other end, proven by the handshake.
    pub fn peer(&self) -> PeerId {
        self.peer
    }

    /// Which way the session's packets go now. Read it again for a later answer.
    pub fn network_path(&self) -> NetworkPath {
        let paths = self.conn.paths();
        match paths.iter().find(|path| path.is_selected()) {
            Some(path) if path.is_relay() => NetworkPath::Relayed,
            Some(path) if path.is_ip() => NetworkPath::Direct,
            _ => NetworkPath::Unknown,
        }
    }

    fn send(stream: quic::SendStream, options: poll::SendOptions<'_, poll::Ungrouped>) -> SendStream {
        let mut stream = SendStream {
            stream,
            end: End::Open,
            stopped: op(),
            parked: Mutex::new(kio::WaiterList::new()),
        };
        poll::SendStream::set_priority(&mut stream, options.priority);
        stream
    }

    fn recv(stream: quic::RecvStream) -> poll::Buffered<RecvStream> {
        poll::Buffered::new(RecvStream { stream })
    }
}

/// The connection's byte counts, read when moq-net's stats ask.
///
/// Holds the connection weakly: the counters may outlive it (moq-net reads the final
/// totals after the end), and a strong handle there would keep it open.
struct Counts(quic::WeakConnectionHandle);

impl moq::WireSource for Counts {
    fn refresh(&self, wire: &moq::Wire) {
        let Some(conn) = self.0.upgrade() else {
            return;
        };
        let stats = conn.stats();
        wire.set_sent_bytes(stats.udp_tx.bytes);
        wire.set_received_bytes(stats.udp_rx.bytes);
        wire.set_lost_bytes(stats.lost_bytes);
    }
}

impl poll::Session for Session {
    type SendStream = SendStream;
    // The carrier returns flow-control credit as it hands bytes over, so leases are
    // buffered on our side.
    type RecvStream = poll::Buffered<RecvStream>;
    type Error = Error;

    fn poll_accept_uni(&self, waiter: &kio::Waiter) -> Poll<Result<Self::RecvStream, Error>> {
        let conn = self.conn.clone();
        let recv = ready!(poll_op(&self.accept_uni, waiter, || async move { conn.accept_uni().await }))?;
        Poll::Ready(Ok(Self::recv(recv)))
    }

    fn poll_accept_bi(&self, waiter: &kio::Waiter) -> Poll<Result<poll::BiStreams<Self>, Error>> {
        let conn = self.conn.clone();
        let (send, recv) = ready!(poll_op(&self.accept_bi, waiter, || async move { conn.accept_bi().await }))?;
        Poll::Ready(Ok((Self::send(send, Default::default()), Self::recv(recv))))
    }

    fn poll_open_uni(
        &self,
        waiter: &kio::Waiter,
        options: poll::SendOptions<'_, poll::Ungrouped>,
    ) -> Poll<Result<SendStream, Error>> {
        let conn = self.conn.clone();
        let send = ready!(poll_op(&self.open_uni, waiter, || async move { conn.open_uni().await }))?;
        Poll::Ready(Ok(Self::send(send, options)))
    }

    fn poll_open_bi(
        &self,
        waiter: &kio::Waiter,
        options: poll::SendOptions<'_, poll::Ungrouped>,
    ) -> Poll<Result<poll::BiStreams<Self>, Error>> {
        let conn = self.conn.clone();
        let (send, recv) = ready!(poll_op(&self.open_bi, waiter, || async move { conn.open_bi().await }))?;
        Poll::Ready(Ok((Self::send(send, options), Self::recv(recv))))
    }

    /// The carrier orders streams by their own priority alone.
    fn send_group(&self, _: i64) -> Option<poll::Ungrouped> {
        None
    }

    /// The carrier cannot rank a datagram against a stream, so `options` are ignored.
    fn send_datagram(&self, payload: Bytes, _: poll::SendOptions<'_, poll::Ungrouped>) -> Result<(), Error> {
        Ok(self.conn.send_datagram(payload)?)
    }

    fn poll_recv_datagram(&self, waiter: &kio::Waiter) -> Poll<Result<Bytes, Error>> {
        let conn = self.conn.clone();
        Poll::Ready(Ok(ready!(poll_op(&self.datagram, waiter, || async move { conn.read_datagram().await }))?))
    }

    fn max_datagram_size(&self) -> usize {
        self.conn.max_datagram_size().unwrap_or(0)
    }

    /// The ALPN, which names the moq version: raw QUIC has nothing else to negotiate with.
    fn protocol(&self) -> Option<&str> {
        std::str::from_utf8(self.conn.alpn()).ok()
    }

    /// Raw QUIC has no request URI, so the room's path rides moq's SETUP.
    fn address(&self) -> moq::Address {
        moq::Address::Setup
    }

    fn close(&self, code: u32, reason: &str) {
        self.conn.close(VarInt::from_u32(code), reason.as_bytes())
    }

    fn poll_closed(&self, waiter: &kio::Waiter) -> Poll<Error> {
        if let Some(reason) = self.conn.close_reason() {
            return Poll::Ready(reason.into());
        }
        let conn = self.conn.clone();
        poll_op(&self.closed, waiter, || async move { conn.closed().await }).map(Error::from)
    }

    fn metrics(&self) -> impl moq::Metrics {
        let paths = self.conn.paths();
        Metrics {
            stats: self.conn.stats(),
            path: paths.iter().find(|path| path.is_selected()).map(|path| path.stats()),
        }
    }

    fn wire(&self) -> Option<moq::Wire> {
        Some(self.wire.clone())
    }

    /// The live connection window can be raised; credit already granted stays granted.
    fn set_limits(&self, limits: moq::Limits) -> Result<(), moq::LimitsError> {
        if let Some(window) = limits.receive_window {
            let window = VarInt::from_u64(window.get()).map_err(|err| moq::LimitsError::Refused(err.to_string()))?;
            self.conn.set_receive_window(window);
        }
        Ok(())
    }
}

/// The connection's counters and its selected path's.
struct Metrics {
    stats: quic::ConnectionStats,
    path: Option<quic::PathStats>,
}

impl moq::Metrics for Metrics {
    fn bytes_lost(&self) -> Option<u64> {
        Some(self.stats.lost_bytes)
    }

    fn packets_sent(&self) -> Option<u64> {
        Some(self.stats.udp_tx.datagrams)
    }

    fn packets_received(&self) -> Option<u64> {
        Some(self.stats.udp_rx.datagrams)
    }

    fn packets_lost(&self) -> Option<u64> {
        Some(self.stats.lost_packets)
    }

    fn rtt(&self) -> Option<std::time::Duration> {
        self.path.as_ref().map(|path| path.rtt)
    }

    /// The congestion controller's own estimate where it gives one, else a window per
    /// round trip.
    fn estimated_send_rate(&self) -> Option<moq_net::bandwidth::Rate> {
        let path = self.path.as_ref()?;
        if let Some(bps) = path.bandwidth_estimate {
            return Some(moq_net::bandwidth::Rate::from_bps(bps));
        }
        let rtt = path.rtt.as_secs_f64();
        (path.cwnd > 0 && rtt > 0.0).then(|| moq_net::bandwidth::Rate::from_bps((path.cwnd as f64 * 8.0 / rtt) as u64))
    }
}

/// How an outgoing stream has ended, from our side.
#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    Open,
    Finished,
    Reset,
}

/// An outgoing stream.
pub struct SendStream {
    stream: quic::SendStream,
    end: End,
    /// The wait for the peer to stop the stream or acknowledge its end.
    stopped: Op<Result<Option<VarInt>, quic::StoppedError>>,
    /// Whoever waits on [`poll::SendStream::poll_closed`]: the carrier does not wake that
    /// wait when this side resets, so a reset wakes them here.
    parked: Mutex<kio::WaiterList>,
}

impl SendStream {
    fn wake_parked(&self) {
        self.parked.lock().unwrap_or_else(|poison| poison.into_inner()).wake();
    }
}

impl poll::SendStream for SendStream {
    type Error = Error;
    type Group = poll::Ungrouped;
    /// The carrier shows no acknowledgments, so no position can be waited on; with
    /// [`poll::Session::reliable_reset`] false moq-net never asks for one.
    type Offset = ();

    fn offset(&self) {}

    fn poll_write(&mut self, waiter: &kio::Waiter, buf: &[u8]) -> Poll<Result<usize, Error>> {
        // Cancel-safe in the carrier: a pending write took nothing from `buf`.
        Pin::new(&mut self.stream)
            .poll_write(&mut waiter.context(), buf)
            .map_err(Error::from)
    }

    fn set_priority(&mut self, priority: i64) {
        let priority = priority.clamp(i32::MIN.into(), i32::MAX.into()) as i32;
        // A closed stream has nothing left to schedule.
        self.stream.set_priority(priority).ok();
    }

    fn set_group(&mut self, group: &poll::Ungrouped) {
        match *group {}
    }

    fn finish(&mut self) -> Result<(), Error> {
        self.stream.finish().map_err(|_| Error(Failure::ClosedStream))?;
        self.end = End::Finished;
        Ok(())
    }

    fn reset(&mut self, code: u32) {
        // A closed stream has nothing left to reset.
        self.stream.reset(VarInt::from_u32(code)).ok();
        self.end = End::Reset;
        self.wake_parked();
    }

    /// A plain reset: the carrier has no RESET_STREAM_AT and cannot tell when the prefix
    /// arrived. moq-net only asks for one where the session reports a reliable reset, which
    /// this one does not.
    fn reset_at(&mut self, _: &(), code: u32) {
        poll::SendStream::reset(self, code)
    }

    fn poll_closed(&self, waiter: &kio::Waiter) -> Poll<Result<(), Error>> {
        waiter.register(&mut self.parked.lock().unwrap_or_else(|poison| poison.into_inner()));
        if self.end == End::Reset {
            return Poll::Ready(Ok(()));
        }
        let stopped = ready!(poll_op(&self.stopped, waiter, || self.stream.stopped()));
        Poll::Ready(match stopped {
            // Finished and acknowledged, or reset by us.
            Ok(None) => Ok(()),
            Ok(Some(code)) => Err(Error(Failure::Stopped(code))),
            Err(err) => Err(err.into()),
        })
    }
}

impl Drop for SendStream {
    /// Reset rather than finish, so a writer that went away is never read as complete: the
    /// carrier's own drop finishes the stream.
    fn drop(&mut self) {
        if self.end == End::Open {
            self.stream.reset(VarInt::from_u32(0)).ok();
        }
    }
}

/// An incoming stream, read as chunks. Dropping it stops the stream (the carrier does so).
pub struct RecvStream {
    stream: quic::RecvStream,
}

impl poll::Chunks for RecvStream {
    type Error = Error;

    fn poll_read_chunk(&mut self, waiter: &kio::Waiter, max: usize) -> Poll<Result<Option<Bytes>, Error>> {
        if max == 0 {
            return Poll::Ready(Ok(Some(Bytes::new())));
        }
        // The carrier's chunk read is cancel-safe and parks the waker on the stream, not
        // in the future, so a future per poll loses nothing and copies nothing.
        let read = std::pin::pin!(self.stream.read_chunk(max));
        read.poll(&mut waiter.context()).map_err(Error::from)
    }

    fn stop(&mut self, code: u32) {
        // A closed stream has nobody left to tell.
        self.stream.stop(VarInt::from_u32(code)).ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use moq::Error as _;

    #[test]
    fn a_peer_close_keeps_its_code_and_reason() {
        let close = ConnectionError::ApplicationClosed(quic::ApplicationClose {
            error_code: VarInt::from_u32(2),
            reason: Bytes::from_static(b"unauthorized"),
        });
        let err = Error::from(close);
        assert_eq!(err.session_error(), Some((2, "unauthorized".to_string())));
        assert!(matches!(
            moq_net::Error::from_transport(err),
            moq_net::Error::Session(moq_net::SessionError::Unauthorized)
        ));
    }

    #[test]
    fn close_kinds_survive_stream_wrappers() {
        let idle = Error::from(quic::ReadError::ConnectionLost(ConnectionError::TimedOut));
        assert_eq!(idle.close_kind(), moq::CloseKind::IdleTimeout);
        assert!(matches!(moq_net::Error::from_transport(idle), moq_net::Error::IdleTimeout));
        let local = Error::from(quic::WriteError::ConnectionLost(ConnectionError::LocallyClosed));
        assert!(matches!(
            moq_net::Error::from_transport(local),
            moq_net::Error::Session(moq_net::SessionError::Cancel)
        ));
    }

    #[test]
    fn stream_codes_are_read_in_the_stream_registry() {
        let stopped = Error::from(quic::WriteError::Stopped(VarInt::from_u32(9)));
        assert_eq!(stopped.stream_error(), Some(9));
        assert_eq!(stopped.session_error(), None);
        let reset = Error::from(quic::ReadError::Reset(VarInt::from_u32(5)));
        assert!(matches!(
            moq_net::Error::from_transport(reset),
            moq_net::Error::Stream(moq_net::StreamError::TooFarBehind)
        ));
        // Past u32 is no code moq knows: a plain transport failure.
        let huge = Error::from(quic::ReadError::Reset(VarInt::from_u64(1 << 40).unwrap()));
        assert_eq!(huge.stream_error(), None);
    }
}
