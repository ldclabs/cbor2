//! Async helpers for complete CBOR item I/O.
//!
//! Serde deserialization is synchronous, so this module does not try to make
//! serde itself resumable. Instead it solves the practical async socket use
//! case: read exactly one complete CBOR item into bytes, or write one complete
//! item out, then hand those bytes to the regular [`from_slice`](crate::from_slice)
//! and [`to_vec`](crate::to_vec) APIs.
//!
//! Enable the `futures` or `tokio` crate features to use the adapters in the
//! `async_io::futures` or `async_io::tokio` modules.
//!
//! Definite containers can batch available bytes within the current item. Use a buffered
//! reader (such as `tokio::io::BufReader`) for sockets as short reads are
//! still needed for headers and indefinite containers.
//!
//! The item walk is iterative, so the futures returned here are plain state
//! machines: when the reader or writer is `Send`, so is the future, and it
//! can be driven by multi-threaded executors such as `tokio::spawn`.
//!
//! # Cancellation safety
//!
//! The read helpers are **not cancellation-safe**, for the same reason as
//! `tokio::io::AsyncReadExt::read_exact`: a read future dropped before
//! completion — a lost `select!` race against a timeout, for example — may
//! have consumed bytes that are gone with it, leaving the stream in the
//! middle of an item. Further reads on that stream would misparse the
//! remainder as fresh items, so discard the connection instead of reusing
//! it. When peers must survive a timed-out read, put the timeout around
//! the connection (closing it on expiry) rather than around an individual
//! read future.

use alloc::vec::Vec;
use core::future::Future;

use serde::{de, ser};

use crate::core::Header;
use crate::de::{Error, DEFAULT_RECURSION_LIMIT};

const CHUNK: usize = 4096;

/// An async source of bytes.
///
/// Runtime-specific socket types can be adapted with a small newtype that
/// calls the runtime's own `read_exact` method.
///
/// The returned future is `Send`, so the [`read_item`]/[`read_value`]
/// helpers stay `Send` even through generic code and can be driven by
/// multi-threaded executors such as `tokio::spawn`. Implementors whose
/// future would not be `Send` are not supported.
pub trait AsyncRead {
    /// Reads exactly `buf.len()` bytes into `buf`.
    ///
    /// Like `tokio::io::AsyncReadExt::read_exact`, this is not expected to
    /// be cancellation-safe: a future dropped mid-read loses the bytes it
    /// already consumed. See the [module docs](self) on cancellation
    /// safety.
    fn read_exact(
        &mut self,
        buf: &mut [u8],
    ) -> impl Future<Output = Result<(), crate::io::Error>> + Send;

    /// Reads up to `buf.len()` bytes, returning as soon as some bytes are
    /// available. Return zero at EOF. Never wait for the buffer to fill.
    ///
    /// The default reads one byte. Override this for transports supporting
    /// short reads to batch members of definite arrays and maps.
    fn read_some(
        &mut self,
        buf: &mut [u8],
    ) -> impl Future<Output = Result<usize, crate::io::Error>> + Send {
        let n = buf.len().min(1);
        let read = self.read_exact(&mut buf[..n]);
        async move {
            match read.await {
                Ok(()) => Ok(n),
                Err(err) if err.kind() == crate::io::ErrorKind::UnexpectedEof => Ok(0),
                Err(err) => Err(err),
            }
        }
    }
}

/// An async sink for bytes.
///
/// Runtime-specific socket types can be adapted with a small newtype that
/// calls the runtime's own `write_all` and `flush` methods.
///
/// The returned futures are `Send`; see [`AsyncRead`].
pub trait AsyncWrite {
    /// Writes all of `data`.
    fn write_all(
        &mut self,
        data: &[u8],
    ) -> impl Future<Output = Result<(), crate::io::Error>> + Send;

    /// Flushes any buffered output.
    fn flush(&mut self) -> impl Future<Output = Result<(), crate::io::Error>> + Send;
}

impl<T: AsyncRead + Send + ?Sized> AsyncRead for &mut T {
    #[inline]
    async fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), crate::io::Error> {
        (**self).read_exact(buf).await
    }

    #[inline]
    async fn read_some(&mut self, buf: &mut [u8]) -> Result<usize, crate::io::Error> {
        (**self).read_some(buf).await
    }
}

impl<T: AsyncWrite + Send + ?Sized> AsyncWrite for &mut T {
    #[inline]
    async fn write_all(&mut self, data: &[u8]) -> Result<(), crate::io::Error> {
        (**self).write_all(data).await
    }

    #[inline]
    async fn flush(&mut self) -> Result<(), crate::io::Error> {
        (**self).flush().await
    }
}

#[cfg(any(feature = "futures", feature = "tokio"))]
macro_rules! runtime_helpers {
    ($label:literal, $read_trait:path, $write_trait:path) => {
        #[doc = concat!("Reads one complete, well-formed CBOR item from a ", $label, " reader.")]
        pub async fn read_item<R>(reader: &mut R) -> Result<alloc::vec::Vec<u8>, Error>
        where
            R: $read_trait + Unpin + Send + ?Sized,
        {
            let mut reader = Reader(reader);
            super::read_item(&mut reader).await
        }

        #[doc = concat!("Reads one complete, well-formed CBOR item from a ", $label, " reader, rejecting items larger than `max_len` bytes.")]
        pub async fn read_item_with_limit<R>(
            reader: &mut R,
            max_len: usize,
        ) -> Result<alloc::vec::Vec<u8>, Error>
        where
            R: $read_trait + Unpin + Send + ?Sized,
        {
            let mut reader = Reader(reader);
            super::read_item_with_limit(&mut reader, max_len).await
        }

        #[doc = concat!("Reads one complete CBOR item from a ", $label, " reader and deserializes it.")]
        pub async fn read_value<T, R>(reader: &mut R) -> Result<T, Error>
        where
            T: de::DeserializeOwned,
            R: $read_trait + Unpin + Send + ?Sized,
        {
            let mut reader = Reader(reader);
            super::read_value(&mut reader).await
        }

        #[doc = concat!("Reads one complete bounded CBOR item from a ", $label, " reader and deserializes it.")]
        pub async fn read_value_with_limit<T, R>(reader: &mut R, max_len: usize) -> Result<T, Error>
        where
            T: de::DeserializeOwned,
            R: $read_trait + Unpin + Send + ?Sized,
        {
            let mut reader = Reader(reader);
            super::read_value_with_limit(&mut reader, max_len).await
        }

        #[doc = concat!("Writes one already-encoded CBOR item to a ", $label, " writer.")]
        pub async fn write_item<W>(writer: &mut W, item: &[u8]) -> Result<(), Error>
        where
            W: $write_trait + Unpin + Send + ?Sized,
        {
            let mut writer = Writer(writer);
            super::write_item(&mut writer, item).await
        }

        #[doc = concat!("Serializes a value to one CBOR item and writes it to a ", $label, " writer.")]
        pub async fn write_value<T, W>(writer: &mut W, value: &T) -> Result<(), crate::ser::Error>
        where
            T: ?Sized + ser::Serialize,
            W: $write_trait + Unpin + Send + ?Sized,
        {
            let mut writer = Writer(writer);
            super::write_value(&mut writer, value).await
        }
    };
}

/// Adapters for [`futures_io::AsyncRead`] and [`futures_io::AsyncWrite`].
///
/// Enabled with the `futures` feature. The read helpers are not
/// cancellation-safe; see the [module docs](super) on cancellation safety.
#[cfg(feature = "futures")]
pub mod futures {
    use core::{future::poll_fn, pin::Pin};

    use serde::{de, ser};

    use super::{AsyncRead, AsyncWrite};
    use crate::de::Error;

    struct Reader<'a, R: ?Sized>(&'a mut R);

    impl<R> AsyncRead for Reader<'_, R>
    where
        R: futures_io::AsyncRead + Unpin + Send + ?Sized,
    {
        async fn read_some(&mut self, buf: &mut [u8]) -> Result<usize, crate::io::Error> {
            poll_fn(|cx| Pin::new(&mut *self.0).poll_read(cx, buf)).await
        }

        async fn read_exact(&mut self, mut buf: &mut [u8]) -> Result<(), crate::io::Error> {
            while !buf.is_empty() {
                let n = self.read_some(buf).await?;
                if n == 0 {
                    return Err(crate::io::ErrorKind::UnexpectedEof.into());
                }

                let rest = core::mem::take(&mut buf);
                let (_, rest) = rest.split_at_mut(n);
                buf = rest;
            }

            Ok(())
        }
    }

    struct Writer<'a, W: ?Sized>(&'a mut W);

    impl<W> AsyncWrite for Writer<'_, W>
    where
        W: futures_io::AsyncWrite + Unpin + Send + ?Sized,
    {
        async fn write_all(&mut self, mut data: &[u8]) -> Result<(), crate::io::Error> {
            while !data.is_empty() {
                let n = poll_fn(|cx| Pin::new(&mut *self.0).poll_write(cx, data)).await?;
                if n == 0 {
                    return Err(crate::io::ErrorKind::WriteZero.into());
                }
                data = &data[n..];
            }

            Ok(())
        }

        async fn flush(&mut self) -> Result<(), crate::io::Error> {
            poll_fn(|cx| Pin::new(&mut *self.0).poll_flush(cx)).await
        }
    }

    runtime_helpers!("futures", futures_io::AsyncRead, futures_io::AsyncWrite);
}

/// Adapters for `tokio::io::AsyncRead` and `tokio::io::AsyncWrite`.
///
/// Enabled with the `tokio` feature. The read helpers are not
/// cancellation-safe; see the [module docs](super) on cancellation safety.
#[cfg(feature = "tokio")]
pub mod tokio {
    use serde::{de, ser};

    use super::{AsyncRead, AsyncWrite};
    use crate::de::Error;

    struct Reader<'a, R: ?Sized>(&'a mut R);

    impl<R> AsyncRead for Reader<'_, R>
    where
        R: ::tokio::io::AsyncRead + Unpin + Send + ?Sized,
    {
        async fn read_some(&mut self, buf: &mut [u8]) -> Result<usize, crate::io::Error> {
            use ::tokio::io::AsyncReadExt as _;
            self.0.read(buf).await
        }

        async fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), crate::io::Error> {
            use ::tokio::io::AsyncReadExt as _;

            self.0.read_exact(buf).await.map(|_| ())
        }
    }

    struct Writer<'a, W: ?Sized>(&'a mut W);

    impl<W> AsyncWrite for Writer<'_, W>
    where
        W: ::tokio::io::AsyncWrite + Unpin + Send + ?Sized,
    {
        async fn write_all(&mut self, data: &[u8]) -> Result<(), crate::io::Error> {
            use ::tokio::io::AsyncWriteExt as _;

            self.0.write_all(data).await
        }

        async fn flush(&mut self) -> Result<(), crate::io::Error> {
            use ::tokio::io::AsyncWriteExt as _;

            self.0.flush().await
        }
    }

    runtime_helpers!("Tokio", ::tokio::io::AsyncRead, ::tokio::io::AsyncWrite);
}

/// Reads one complete, well-formed CBOR item from an async reader.
///
/// The returned bytes are exactly the item read from the stream. Text strings
/// are validated as UTF-8 and nesting is bounded by the same recursion limit
/// as the synchronous deserializer.
///
/// Not cancellation-safe; see the [module docs](self).
pub async fn read_item<R: AsyncRead + ?Sized>(reader: &mut R) -> Result<Vec<u8>, Error> {
    read_item_inner(reader, None).await
}

/// Reads one complete, well-formed CBOR item from an async reader,
/// rejecting items larger than `max_len` bytes.
///
/// The limit is checked against the exact encoded item length, including
/// headers and string bodies. Use this for untrusted async streams when an
/// external transport or framing layer does not already impose a message
/// size limit.
///
/// Not cancellation-safe; see the [module docs](self).
pub async fn read_item_with_limit<R: AsyncRead + ?Sized>(
    reader: &mut R,
    max_len: usize,
) -> Result<Vec<u8>, Error> {
    read_item_inner(reader, Some(max_len)).await
}

/// Reads one complete CBOR item and deserializes it into an owned value.
///
/// Borrowed output cannot be returned from this helper because the temporary
/// item buffer is owned by the function. Use [`read_item`] plus
/// [`from_slice`](crate::from_slice) when the caller wants to keep the buffer
/// alive and borrow from it.
///
/// Not cancellation-safe; see the [module docs](self).
pub async fn read_value<T, R>(reader: &mut R) -> Result<T, Error>
where
    T: de::DeserializeOwned,
    R: AsyncRead + ?Sized,
{
    let item = read_item(reader).await?;
    crate::from_slice(&item)
}

/// Reads one bounded CBOR item and deserializes it into an owned value.
///
/// This is the bounded counterpart of [`read_value`]; see
/// [`read_item_with_limit`] for the limit semantics.
///
/// Not cancellation-safe; see the [module docs](self).
pub async fn read_value_with_limit<T, R>(reader: &mut R, max_len: usize) -> Result<T, Error>
where
    T: de::DeserializeOwned,
    R: AsyncRead + ?Sized,
{
    let item = read_item_with_limit(reader, max_len).await?;
    crate::from_slice(&item)
}

/// Writes one already-encoded CBOR item to an async writer.
///
/// The bytes are validated before writing so a caller cannot accidentally
/// send a partial item or a CBOR sequence through this exact-one-item helper.
pub async fn write_item<W: AsyncWrite + ?Sized>(writer: &mut W, item: &[u8]) -> Result<(), Error> {
    crate::validate_slice(item)?;
    writer.write_all(item).await.map_err(Error::Io)?;
    writer.flush().await.map_err(Error::Io)
}

/// Serializes a value to one CBOR item and writes it to an async writer.
pub async fn write_value<T, W>(writer: &mut W, value: &T) -> Result<(), crate::ser::Error>
where
    T: ?Sized + ser::Serialize,
    W: AsyncWrite + ?Sized,
{
    let item = crate::to_vec(value)?;
    writer
        .write_all(&item)
        .await
        .map_err(crate::ser::Error::Io)?;
    writer.flush().await.map_err(crate::ser::Error::Io)
}

// Read into the final item. Only bytes[..filled] have arrived. The rest
// is reusable space for short reads, never visible to the parser.
struct Framer<'a, R: ?Sized> {
    reader: &'a mut R,
    bytes: Vec<u8>,
    filled: usize,
    pos: usize,
    limit: Option<usize>,
    // Minimum remaining bytes required by all open frames when `limit` is set:
    // one per remaining definite member, one per open indefinite container's
    // break byte, plus one for an outstanding indefinite map value.
    pending: usize,
}

impl<R: AsyncRead + ?Sized> Framer<'_, R> {
    fn check_size(&self, extra: usize) -> Result<(), Error> {
        if let Some(limit) = self.limit {
            let left = limit.saturating_sub(self.pos);
            if self.pending > left || extra > left - self.pending {
                return Err(Error::semantic(self.pos, "CBOR item exceeds size limit"));
            }
        }
        Ok(())
    }

    fn add_pending(&mut self, n: usize) -> Result<(), Error> {
        if self.limit.is_some() {
            self.pending = self
                .pending
                .checked_add(n)
                .ok_or_else(|| Error::semantic(self.pos, "CBOR item exceeds size limit"))?;
            self.check_size(0)?;
        }
        Ok(())
    }

    fn sub_pending(&mut self, n: usize) {
        if self.limit.is_some() {
            self.pending -= n;
        }
    }

    fn reserve_space(&mut self, len: usize) {
        let end = self.filled + len;
        if self.bytes.len() < end {
            self.bytes.resize(end, 0);
        }
    }

    // Only wait for bytes required by a known header or string body.
    async fn ensure(&mut self, len: usize) -> Result<(), Error> {
        self.check_size(len)?;
        let mut missing = len.saturating_sub(self.filled - self.pos);
        while missing > 0 {
            let n = missing.min(CHUNK);
            let start = self.filled;
            self.reserve_space(n);
            self.reader
                .read_exact(&mut self.bytes[start..start + n])
                .await?;
            self.filled += n;
            missing -= n;
        }
        Ok(())
    }

    // A complete member needs at least one byte, but an invalid prefix
    // can already be conclusive before any subsequent members arrive.
    async fn prefetch(&mut self, remaining: usize) -> Result<(), Error> {
        let n = remaining.min(CHUNK);
        let start = self.filled;
        self.reserve_space(n);
        let read = self
            .reader
            .read_some(&mut self.bytes[start..start + n])
            .await?;
        if read == 0 {
            return Err(crate::io::Error::from(crate::io::ErrorKind::UnexpectedEof).into());
        }
        if read > n {
            return Err(crate::io::Error::from(crate::io::ErrorKind::InvalidData).into());
        }
        self.filled += read;
        Ok(())
    }

    async fn header(&mut self) -> Result<Header, Error> {
        self.ensure(1).await?;
        let start = self.pos;
        let first = self.bytes[start];
        self.pos += 1;
        if let n @ 24..=27 = first & 31 {
            let width = 1 << (n - 24);
            self.ensure(width).await?;
        }
        let (arg, len) =
            crate::core::header_arg(first, start, |n| Ok(&self.bytes[start + 1..=start + n]))?;
        self.pos = start + len;
        Ok(crate::core::decode_header(first, arg, start)?)
    }

    async fn body(&mut self, len: usize, text: bool) -> Result<(), Error> {
        self.ensure(len).await?;
        let start = self.pos;
        self.pos += len;
        if text {
            core::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| Error::Syntax(start))?;
        }
        Ok(())
    }

    // Each segment is a definite string of the same type, with its own
    // UTF-8 boundary.
    async fn segments(&mut self, text: bool) -> Result<(), Error> {
        self.add_pending(1)?;
        loop {
            self.sub_pending(1);
            let start = self.pos;
            let len = match self.header().await? {
                Header::Break => return Ok(()),
                Header::Text(Some(len)) if text => len,
                Header::Bytes(Some(len)) if !text => len,
                _ => return Err(Error::Syntax(start)),
            };
            self.add_pending(1)?;
            self.body(len, text).await?;
        }
    }
}

enum Frame {
    // Map keys and values count separately. A tag has exactly one child.
    Definite(usize),
    IndefArray,
    IndefMap { value: bool },
}

async fn read_item_inner<R: AsyncRead + ?Sized>(
    reader: &mut R,
    max_len: Option<usize>,
) -> Result<Vec<u8>, Error> {
    let mut input = Framer {
        reader,
        bytes: Vec::new(),
        filled: 0,
        pos: 0,
        limit: max_len,
        pending: usize::from(max_len.is_some()),
    };
    input.check_size(0)?;
    let mut stack = Vec::with_capacity(8);
    stack.push(Frame::Definite(1));

    while !stack.is_empty() {
        let too_deep = stack.len() > DEFAULT_RECURSION_LIMIT;
        let frame = stack.last_mut().expect("non-empty");
        if let Frame::Definite(remaining) = frame {
            if *remaining == 0 {
                stack.pop();
                continue;
            }
            if !too_deep {
                if input.pos == input.filled {
                    input.prefetch(*remaining).await?;
                }
                let (count, len) =
                    crate::core::scalar_prefix(&input.bytes[input.pos..input.filled], *remaining);
                *remaining -= count;
                input.sub_pending(count);
                input.pos += len;
                input.check_size(0)?;
                if *remaining == 0 || input.pos == input.filled {
                    continue;
                }
            }
        }
        input.sub_pending(1);

        let start = input.pos;
        let header = input.header().await?;
        if header == Header::Break {
            match frame {
                Frame::IndefArray | Frame::IndefMap { value: false } => {
                    stack.pop();
                    continue;
                }
                Frame::IndefMap { value: true } => return Err(Error::Syntax(start)),
                Frame::Definite(_) if !too_deep => return Err(Error::Syntax(start)),
                Frame::Definite(_) => return Err(Error::RecursionLimitExceeded),
            }
        }
        // At the depth limit an empty indefinite container may still close.
        if too_deep {
            return Err(Error::RecursionLimitExceeded);
        }
        match frame {
            Frame::Definite(n) => *n -= 1,
            Frame::IndefArray => input.add_pending(1)?,
            Frame::IndefMap { value } => {
                if !*value {
                    *value = true;
                    input.add_pending(2)?;
                } else {
                    *value = false;
                }
            }
        }
        let child = match header {
            Header::Bytes(Some(len)) => {
                input.body(len, false).await?;
                continue;
            }
            Header::Text(Some(len)) => {
                input.body(len, true).await?;
                continue;
            }
            Header::Bytes(None) => {
                input.segments(false).await?;
                continue;
            }
            Header::Text(None) => {
                input.segments(true).await?;
                continue;
            }
            Header::Tag(_) => Frame::Definite(1),
            Header::Array(Some(n)) => Frame::Definite(n),
            Header::Map(Some(n)) => Frame::Definite(n.checked_mul(2).ok_or(Error::Syntax(start))?),
            Header::Array(None) => Frame::IndefArray,
            Header::Map(None) => Frame::IndefMap { value: false },
            Header::Positive(_) | Header::Negative(_) | Header::Float(_) | Header::Simple(_) => {
                continue
            }
            Header::Break => unreachable!("handled above"),
        };
        let min_bytes = match child {
            Frame::Definite(n) => n,
            Frame::IndefArray | Frame::IndefMap { .. } => 1,
        };
        input.add_pending(min_bytes)?;
        stack.push(child);
    }
    debug_assert_eq!(input.pending, 0);
    debug_assert_eq!(input.pos, input.filled);
    input.bytes.truncate(input.filled);
    Ok(input.bytes)
}
