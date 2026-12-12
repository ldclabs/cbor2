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
//! Definite containers batch reads within the current item. Use a buffered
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
        async fn read_exact(&mut self, mut buf: &mut [u8]) -> Result<(), crate::io::Error> {
            while !buf.is_empty() {
                let n = poll_fn(|cx| Pin::new(&mut *self.0).poll_read(cx, buf)).await?;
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

// Read directly into the final item. Bytes beyond pos are guaranteed to
// belong to it: every outstanding member in a definite container needs at
// least one byte, even when its eventual header or body takes more.
struct Framer<'a, R: ?Sized> {
    reader: &'a mut R,
    bytes: Vec<u8>,
    pos: usize,
    limit: usize,
}

impl<R: AsyncRead + ?Sized> Framer<'_, R> {
    async fn ensure(&mut self, len: usize) -> Result<(), Error> {
        if len > self.limit - self.pos {
            return Err(Error::semantic(self.pos, "CBOR item exceeds size limit"));
        }
        let end = self.pos + len;
        while self.bytes.len() < end {
            let used = self.bytes.len();
            self.bytes.resize(used + (end - used).min(CHUNK), 0);
            self.reader.read_exact(&mut self.bytes[used..]).await?;
        }
        Ok(())
    }

    async fn header(&mut self) -> Result<Header, Error> {
        if self.pos == self.bytes.len() {
            self.ensure(1).await?;
        }
        let start = self.pos;
        let first = self.bytes[start];
        self.pos += 1;
        if let n @ 24..=27 = first & 31 {
            let width = 1 << (n - 24);
            if width > self.bytes.len() - self.pos {
                self.ensure(width).await?;
            }
        }
        let (arg, len) =
            crate::core::header_arg(first, start, |n| Ok(&self.bytes[start + 1..=start + n]))?;
        self.pos = start + len;
        Ok(crate::core::decode_header(first, arg, start)?)
    }

    async fn body(&mut self, len: usize, text: bool) -> Result<(), Error> {
        if len > self.bytes.len() - self.pos {
            self.ensure(len).await?;
        }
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
        loop {
            let start = self.pos;
            let len = match self.header().await? {
                Header::Break => return Ok(()),
                Header::Text(Some(len)) if text => len,
                Header::Bytes(Some(len)) if !text => len,
                _ => return Err(Error::Syntax(start)),
            };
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
        pos: 0,
        limit: max_len.unwrap_or(usize::MAX),
    };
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
            if too_deep {
                return Err(Error::RecursionLimitExceeded);
            }
            // Never request more than a bounded chunk or the remaining
            // budget. Incomplete headers fall through to the normal parser.
            if input.pos == input.bytes.len() {
                input.ensure((*remaining).min(CHUNK)).await?;
            }
            let (count, len) = crate::core::scalar_prefix(&input.bytes[input.pos..], *remaining);
            *remaining -= count;
            input.pos += len;
            if *remaining == 0 || input.pos == input.bytes.len() {
                continue;
            }
        }

        let start = input.pos;
        let header = input.header().await?;
        if header == Header::Break {
            if !matches!(frame, Frame::IndefArray | Frame::IndefMap { value: false }) {
                return Err(Error::Syntax(start));
            }
            stack.pop();
            continue;
        }
        // At the depth limit an empty indefinite container may still close.
        if too_deep {
            return Err(Error::RecursionLimitExceeded);
        }
        match frame {
            Frame::Definite(n) => *n -= 1,
            Frame::IndefArray => {}
            Frame::IndefMap { value } => *value = !*value,
        }
        match header {
            Header::Bytes(Some(len)) => input.body(len, false).await?,
            Header::Text(Some(len)) => input.body(len, true).await?,
            Header::Bytes(None) => input.segments(false).await?,
            Header::Text(None) => input.segments(true).await?,
            Header::Tag(_) => stack.push(Frame::Definite(1)),
            Header::Array(Some(n)) => stack.push(Frame::Definite(n)),
            Header::Map(Some(n)) => stack.push(Frame::Definite(
                n.checked_mul(2).ok_or(Error::Syntax(start))?,
            )),
            Header::Array(None) => stack.push(Frame::IndefArray),
            Header::Map(None) => stack.push(Frame::IndefMap { value: false }),
            Header::Positive(_) | Header::Negative(_) | Header::Float(_) | Header::Simple(_) => {}
            Header::Break => unreachable!("handled above"),
        }
    }
    debug_assert_eq!(input.pos, input.bytes.len());
    Ok(input.bytes)
}
