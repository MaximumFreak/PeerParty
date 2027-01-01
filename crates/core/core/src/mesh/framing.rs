use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

use super::types::WireFrame;

/// Room made for a frame's body before its bytes arrive: a length alone doesn't get a
/// peer a big allocation, sending the bytes does.
pub(super) const FRAME_PREALLOC: usize = 64 * 1024;
/// Maximum bytes coalesced into one write batch before flushing to the transport.
/// Matches `inet::bridge::WRITE_CHUNK` so a full batch hits a direct tunnel in one lock.
pub(super) const WRITE_BATCH_MAX: usize = 64 * 1024;

/// Appends a length-prefixed frame into a coalesced write buffer.
fn push_frame(buf: &mut Vec<u8>, body: &[u8]) {
    buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
    buf.extend_from_slice(body);
}

/// Drains queued frames from `rx` into `writer`, coalescing bursts of small frames that
/// are already queued into a single write (up to `WRITE_BATCH_MAX`) while preserving
/// exact framing, ordering, and `queued` byte accounting. Returns `true` when the queue
/// closes cleanly, `false` on a write error.
pub(super) fn run_writer(
    writer: &mut impl Write,
    rx: mpsc::Receiver<WireFrame>,
    queued: &AtomicUsize,
) -> bool {
    let mut batch = Vec::new();
    let mut pending: Option<WireFrame> = None;
    loop {
        let first = match pending.take() {
            Some(frame) => frame,
            None => match rx.recv() {
                Ok(frame) => frame,
                Err(_) => return true,
            },
        };
        let first_wire = 4usize.saturating_add(first.len());
        if first_wire.saturating_add(4) > WRITE_BATCH_MAX {
            let ok = write_frame(writer, &first).is_ok();
            queued.fetch_sub(first.len(), Ordering::Relaxed);
            if !ok {
                return false;
            }
            continue;
        }
        let next = match rx.try_recv() {
            Ok(frame) => frame,
            Err(mpsc::TryRecvError::Empty) => {
                let ok = write_frame(writer, &first).is_ok();
                queued.fetch_sub(first.len(), Ordering::Relaxed);
                if !ok {
                    return false;
                }
                continue;
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                let ok = write_frame(writer, &first).is_ok();
                queued.fetch_sub(first.len(), Ordering::Relaxed);
                return ok;
            }
        };
        if first_wire.saturating_add(4).saturating_add(next.len()) > WRITE_BATCH_MAX {
            let ok = write_frame(writer, &first).is_ok();
            queued.fetch_sub(first.len(), Ordering::Relaxed);
            if !ok {
                queued.fetch_sub(next.len(), Ordering::Relaxed);
                return false;
            }
            pending = Some(next);
            continue;
        }
        batch.clear();
        push_frame(&mut batch, &first);
        push_frame(&mut batch, &next);
        let mut batch_queued = first.len().saturating_add(next.len());
        let mut disconnected = false;
        while batch.len() < WRITE_BATCH_MAX {
            match rx.try_recv() {
                Ok(frame) => {
                    if 4usize.saturating_add(frame.len())
                        <= WRITE_BATCH_MAX.saturating_sub(batch.len())
                    {
                        push_frame(&mut batch, &frame);
                        batch_queued = batch_queued.saturating_add(frame.len());
                    } else {
                        pending = Some(frame);
                        break;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        let ok = writer.write_all(&batch).is_ok();
        queued.fetch_sub(batch_queued, Ordering::Relaxed);
        if !ok {
            if let Some(frame) = pending.take() {
                queued.fetch_sub(frame.len(), Ordering::Relaxed);
            }
            return false;
        }
        if disconnected {
            return true;
        }
    }
}

/// Writes the length, then the body, without copying the body (frames run to
/// MAX_FRAME): one vectored write carries both when it can, so a small frame still goes
/// out as one segment.
pub(super) fn write_frame(w: &mut impl Write, body: &[u8]) -> io::Result<()> {
    let len = (body.len() as u32).to_le_bytes();
    let mut head: &[u8] = &len;
    let mut rest = body;
    while !head.is_empty() {
        match w.write_vectored(&[io::IoSlice::new(head), io::IoSlice::new(rest)]) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) if n < head.len() => head = head.get(n..).unwrap_or(&[]),
            Ok(n) => {
                rest = rest.get(n - head.len()..).unwrap_or(&[]);
                head = &[];
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    w.write_all(rest)
}

/// A frame of at most `max` bytes: a longer one is an error before any of it is read
/// (or room made for it). Room for the body grows as its bytes arrive.
pub(super) fn read_frame_max(r: &mut impl Read, max: usize) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    read_frame_into(r, max, &mut body)?;
    Ok(body)
}

/// `read_frame_max` into `body`, which a connection's reader keeps from frame to frame
/// rather than allocating one a message. After a big frame it goes back to
/// FRAME_PREALLOC, so a peer's one large message isn't held for the connection's life.
pub(super) fn read_frame_into(r: &mut impl Read, max: usize, body: &mut Vec<u8>) -> io::Result<()> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    body.clear();
    if body.capacity() > FRAME_PREALLOC {
        body.shrink_to(FRAME_PREALLOC);
    }
    body.reserve(len.min(FRAME_PREALLOC));
    r.take(len as u64).read_to_end(body)?;
    if body.len() != len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}
