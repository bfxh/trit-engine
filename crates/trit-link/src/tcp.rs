//! Blocking `std::net` transport helpers over the link wire format.
//!
//! Nothing here starts a thread or an async runtime. [`FrameChannel`] wraps any
//! blocking `Read + Write` stream and sends/receives whole frames;
//! [`configure_tcp_stream`] sets OS-level read/write timeouts so a stuck peer
//! cannot block a caller forever. A server is built by accepting a
//! [`std::net::TcpStream`], configuring timeouts, wrapping it in a
//! [`FrameChannel`], and feeding decoded messages to
//! [`crate::AuthoritativeServer::handle_message`] (or the individual methods)
//! from the thread that owns the server.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use crate::wire::{self, Limits, Message, WireError};

/// A blocking framed channel over any `Read + Write` stream.
///
/// `send` writes one complete frame and flushes; `recv` reads one frame with
/// the configured [`Limits`]. A framing error leaves the stream position
/// undefined, so callers should close the stream after any error other than a
/// clean `Ok(None)` EOF.
#[derive(Debug)]
pub struct FrameChannel<S> {
    stream: S,
    limits: Limits,
}

impl<S: Read + Write> FrameChannel<S> {
    /// Wrap `stream` with the decode limits used by [`FrameChannel::recv`].
    pub fn new(stream: S, limits: Limits) -> Self {
        Self { stream, limits }
    }

    /// Encode and write one message, then flush the stream.
    pub fn send(&mut self, message: &Message) -> Result<(), WireError> {
        wire::write_frame(&mut self.stream, message)?;
        self.stream.flush().map_err(WireError::Io)
    }

    /// Read one message; `Ok(None)` means the peer closed cleanly at a frame
    /// boundary, while a read timeout or reset surfaces as [`WireError::Io`].
    pub fn recv(&mut self) -> Result<Option<Message>, WireError> {
        wire::read_frame(&mut self.stream, &self.limits)
    }

    /// Decode limits used by [`FrameChannel::recv`].
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Borrow the underlying stream.
    pub fn get_ref(&self) -> &S {
        &self.stream
    }

    /// Mutably borrow the underlying stream.
    pub fn get_mut(&mut self) -> &mut S {
        &mut self.stream
    }

    /// Consume the channel and return the underlying stream.
    pub fn into_inner(self) -> S {
        self.stream
    }
}

/// Apply OS read/write timeouts to a TCP stream.
///
/// `None` clears the timeout (blocking indefinitely); `Some(duration)` bounds a
/// single read or write, after which the operation fails with an I/O error of
/// kind `WouldBlock` or `TimedOut`. The authority simulation never reads a
/// clock: timeouts belong to the transport and to the caller.
pub fn configure_tcp_stream(
    stream: &TcpStream,
    read_timeout: Option<Duration>,
    write_timeout: Option<Duration>,
) -> io::Result<()> {
    stream.set_read_timeout(read_timeout)?;
    stream.set_write_timeout(write_timeout)?;
    Ok(())
}

/// Configure an accepted or connected `TcpStream` (timeouts plus `TCP_NODELAY`)
/// and wrap it in a [`FrameChannel`].
pub fn frame_tcp(
    stream: TcpStream,
    read_timeout: Option<Duration>,
    write_timeout: Option<Duration>,
    limits: Limits,
) -> io::Result<FrameChannel<TcpStream>> {
    configure_tcp_stream(&stream, read_timeout, write_timeout)?;
    stream.set_nodelay(true)?;
    Ok(FrameChannel::new(stream, limits))
}

/// Connect to `address` with a bounded connect timeout, then configure the
/// stream like [`frame_tcp`] and wrap it in a [`FrameChannel`].
///
/// Typical client setup: `connect_timeout`, read timeout and write timeout of a
/// couple of seconds, and `config.outbound_limits()` as the decode limits.
pub fn connect_tcp(
    address: &SocketAddr,
    connect_timeout: Duration,
    read_timeout: Option<Duration>,
    write_timeout: Option<Duration>,
    limits: Limits,
) -> io::Result<FrameChannel<TcpStream>> {
    let stream = TcpStream::connect_timeout(address, connect_timeout)?;
    frame_tcp(stream, read_timeout, write_timeout, limits)
}
