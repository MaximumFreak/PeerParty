//! Batched TLS 1.3 record writer to coalesce large video frames into fewer socket writes.

use std::io::{self, IoSlice, Write};
use std::sync::atomic::AtomicBool;

use super::{MAX_RECORD_PLAINTEXT, REC_APP_DATA, TrafficCipher, maybe_send_reciprocal_key_update};

/// Maximum plaintext bytes batched into a single `inner.write_all` call (16 TLS records).
pub(super) const MAX_BATCH_PLAINTEXT: usize = 16 * MAX_RECORD_PLAINTEXT;
/// Upper retention cap for `write_scratch` so occasional large frames do not pin excess memory.
const MAX_SCRATCH_RETAIN: usize = MAX_BATCH_PLAINTEXT + 16 * 32;

fn trim_scratch(scratch: &mut Vec<u8>) {
    if scratch.capacity() > MAX_SCRATCH_RETAIN {
        scratch.shrink_to(MAX_SCRATCH_RETAIN);
    }
}

pub(super) fn write_all_batched<W: Write>(
    inner: &mut W,
    cipher: &mut TrafficCipher,
    scratch: &mut Vec<u8>,
    key_update_requested: &AtomicBool,
    buf: &[u8],
) -> io::Result<()> {
    if buf.is_empty() {
        return Ok(());
    }
    maybe_send_reciprocal_key_update(inner, cipher, scratch, key_update_requested)?;
    for batch in buf.chunks(MAX_BATCH_PLAINTEXT) {
        let recs = batch.len().div_ceil(MAX_RECORD_PLAINTEXT);
        scratch.clear();
        scratch.reserve(batch.len().saturating_add(recs.saturating_mul(22)));
        for plain in batch.chunks(MAX_RECORD_PLAINTEXT) {
            let start = scratch.len();
            scratch.extend_from_slice(&[0u8; 5]);
            scratch.extend_from_slice(plain);
            cipher.encrypt_record_at(REC_APP_DATA, scratch, start)?;
        }
        inner.write_all(scratch)?;
    }
    trim_scratch(scratch);
    Ok(())
}

pub(super) fn write_vectored_batched<W: Write>(
    inner: &mut W,
    cipher: &mut TrafficCipher,
    scratch: &mut Vec<u8>,
    key_update_requested: &AtomicBool,
    bufs: &[IoSlice<'_>],
) -> io::Result<usize> {
    let mut total_avail = 0usize;
    for buf in bufs {
        total_avail = total_avail.saturating_add(buf.len());
        if total_avail >= MAX_BATCH_PLAINTEXT {
            break;
        }
    }
    if total_avail == 0 {
        return Ok(0);
    }
    maybe_send_reciprocal_key_update(inner, cipher, scratch, key_update_requested)?;
    let cap = total_avail.min(MAX_BATCH_PLAINTEXT);
    let recs = cap.div_ceil(MAX_RECORD_PLAINTEXT);
    scratch.clear();
    scratch.reserve(cap.saturating_add(recs.saturating_mul(22)));

    let mut remaining = cap;
    let mut written = 0usize;
    let mut buf_iter = bufs.iter();
    let mut cur: &[u8] = &[];
    let mut exhausted = false;
    while remaining > 0 && !exhausted {
        let rec_cap = remaining.min(MAX_RECORD_PLAINTEXT);
        let start = scratch.len();
        scratch.extend_from_slice(&[0u8; 5]);
        let mut rec_rem = rec_cap;
        while rec_rem > 0 {
            if cur.is_empty() {
                let Some(next) = buf_iter.next() else {
                    exhausted = true;
                    break;
                };
                cur = next;
                continue;
            }
            let take = cur.len().min(rec_rem);
            let Some(src) = cur.get(..take) else {
                exhausted = true;
                break;
            };
            scratch.extend_from_slice(src);
            cur = cur.get(take..).unwrap_or_default();
            written = written.saturating_add(take);
            remaining = remaining.saturating_sub(take);
            rec_rem = rec_rem.saturating_sub(take);
        }
        if scratch.len() > start.saturating_add(5) {
            cipher.encrypt_record_at(REC_APP_DATA, scratch, start)?;
        } else {
            scratch.truncate(start);
        }
    }
    inner.write_all(scratch)?;
    trim_scratch(scratch);
    Ok(written)
}
