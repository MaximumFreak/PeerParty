//! Non-blocking Unix domain socket IPC client for PeerParty's native Linux Vulkan
//! DMA-BUF capture layer. Sends `DmabufMsg` payloads with `SCM_RIGHTS` file descriptors
//! to the Linux host compositor and drains `DmabufMsg::Release` replies without blocking.

use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;

use peerparty_protocol::dmabuf::{DmabufHello, DmabufMsg, DmabufRelease, MAX_MSG_BYTES};
use peerparty_protocol::env;

const MAX_SEND_FDS: usize = 8;
const MAX_RECV_BUF: usize = 4096;

/// Sends a 4-byte LE length-prefixed `payload` along with `fds` via `SCM_RIGHTS` over Unix
/// socket `fd`, matching `launcher/src/host/dmabuf.rs`.
///
/// Uses `MSG_NOSIGNAL` so a closed host socket never delivers `SIGPIPE` to the game.
pub(crate) fn send_msg_with_fds(fd: RawFd, payload: &[u8], fds: &[RawFd]) -> io::Result<()> {
    if payload.is_empty() || payload.len() > MAX_RECV_BUF || fds.len() > MAX_SEND_FDS {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid dmabuf payload or fd count"));
    }

    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(payload);

    // 128 bytes of 8-byte-aligned ancillary storage covers up to MAX_SEND_FDS (8) fds.
    let mut cmsg_buf = [0u64; 16];
    let mut sent = 0usize;
    while sent < frame.len() {
        let mut iov = libc::iovec {
            iov_base: frame[sent..].as_ptr() as *mut libc::c_void,
            iov_len: frame.len() - sent,
        };
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;

        if sent == 0 && !fds.is_empty() {
            let fds_bytes = std::mem::size_of_val(fds);
            let space = unsafe { libc::CMSG_SPACE(fds_bytes as u32) } as usize;
            if space > std::mem::size_of_val(&cmsg_buf) {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "cmsg buffer overflow"));
            }
            cmsg_buf.fill(0);
            msg.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
            msg.msg_controllen = space as _;

            let cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
            if cmsg.is_null() {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "missing cmsg header"));
            }
            unsafe {
                (*cmsg).cmsg_level = libc::SOL_SOCKET;
                (*cmsg).cmsg_type = libc::SCM_RIGHTS;
                (*cmsg).cmsg_len = libc::CMSG_LEN(fds_bytes as u32) as _;
                std::ptr::copy_nonoverlapping(fds.as_ptr() as *const u8, libc::CMSG_DATA(cmsg), fds_bytes);
            }
        }

        let n = unsafe { libc::sendmsg(fd, &msg, libc::MSG_NOSIGNAL) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "short sendmsg"));
        }
        sent += n as usize;
    }
    Ok(())
}

/// Non-blocking Unix socket client connected to the host compositor's DMA-BUF socket.
pub(crate) struct DmabufClient {
    stream: UnixStream,
    recv_buf: Vec<u8>,
}

impl DmabufClient {
    /// Connects to `PEERPARTY_DMABUF_SOCK` and sends the initial `DmabufMsg::Hello`.
    /// Returns `None` if the env var is unset or the host socket is unavailable.
    pub(crate) fn connect() -> Option<Self> {
        let sock_path = std::env::var(env::DMABUF_SOCK).ok()?;
        if sock_path.trim().is_empty() {
            return None;
        }
        let stream = UnixStream::connect(&sock_path).ok()?;
        stream.set_nonblocking(true).ok()?;

        let slot = std::env::var(env::PLAYER_SLOT)
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .unwrap_or(0);
        let hello = DmabufMsg::Hello(DmabufHello { pid: std::process::id(), slot });
        let client = Self { stream, recv_buf: Vec::with_capacity(128) };
        client.send_msg(&hello, &[]).ok()?;
        Some(client)
    }

    /// Encodes and sends `msg` with optional `SCM_RIGHTS` file descriptors.
    pub(crate) fn send_msg(&self, msg: &DmabufMsg, fds: &[RawFd]) -> io::Result<()> {
        let payload = msg.encode();
        send_msg_with_fds(self.stream.as_raw_fd(), &payload, fds)
    }

    /// Drains any pending `DmabufMsg::Release` messages from the host without blocking.
    pub(crate) fn try_recv_releases(&mut self) -> Vec<DmabufRelease> {
        let mut tmp = [0u8; 256];
        let fd = self.stream.as_raw_fd();
        loop {
            let n = unsafe { libc::recv(fd, tmp.as_mut_ptr() as *mut libc::c_void, tmp.len(), libc::MSG_DONTWAIT) };
            if n > 0 {
                let take = (n as usize).min(MAX_RECV_BUF.saturating_sub(self.recv_buf.len()));
                if take > 0 {
                    self.recv_buf.extend_from_slice(&tmp[..take]);
                }
                if (n as usize) < tmp.len() {
                    break;
                }
            } else if n == 0 {
                break;
            } else {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
        }

        let mut releases = Vec::new();
        while self.recv_buf.len() >= 4 {
            let len = u32::from_le_bytes(self.recv_buf[..4].try_into().unwrap()) as usize;
            if len == 0 || len > MAX_MSG_BYTES {
                self.recv_buf.clear();
                break;
            }
            if self.recv_buf.len() < 4 + len {
                break;
            }
            if let Some(DmabufMsg::Release(rel)) = DmabufMsg::decode(&self.recv_buf[4..4 + len]) {
                releases.push(rel);
            }
            self.recv_buf.drain(..4 + len);
        }
        releases
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::dmabuf::{
        DRM_FORMAT_MOD_LINEAR, DmabufPlane, DmabufSurface, MAX_PLANES,
    };
    use peerparty_protocol::frame_ring;

    fn recv_msg_with_fds(fd: RawFd) -> io::Result<(Vec<u8>, Vec<RawFd>)> {
        let mut buf = [0u8; 4 + MAX_MSG_BYTES];
        let mut iov = libc::iovec {
            iov_base: buf.as_mut_ptr() as *mut libc::c_void,
            iov_len: buf.len(),
        };
        let mut cmsg_buf = [0u64; 16];
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = std::mem::size_of_val(&cmsg_buf) as _;

        let n = unsafe { libc::recvmsg(fd, &mut msg, 0) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        let n = n as usize;
        assert!(n >= 4, "missing 4-byte length prefix");
        let len = u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize;
        assert_eq!(n, 4 + len, "length prefix mismatch");

        let mut fds = Vec::new();
        let mut cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
        while !cmsg.is_null() {
            unsafe {
                if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                    let header_len = libc::CMSG_LEN(0) as usize;
                    #[allow(clippy::unnecessary_cast)]
                    let cmsg_len = (*cmsg).cmsg_len as usize;
                    if cmsg_len >= header_len {
                        let count = (cmsg_len - header_len) / std::mem::size_of::<RawFd>();
                        let data = libc::CMSG_DATA(cmsg) as *const RawFd;
                        for i in 0..count {
                            fds.push(std::ptr::read_unaligned(data.add(i)));
                        }
                    }
                }
                cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
            }
        }
        Ok((buf[4..4 + len].to_vec(), fds))
    }

    #[test]
    fn send_msg_with_fds_round_trip_over_unix_pair() {
        let (tx, rx) = UnixStream::pair().expect("unix stream pair");
        let mut pipe_fds = [0 as RawFd; 2];
        assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
        let (pipe_r, pipe_w) = (pipe_fds[0], pipe_fds[1]);

        let mut planes = [DmabufPlane::default(); MAX_PLANES];
        planes[0] = DmabufPlane { offset: 0, stride: 1280 * 4 };
        let surface = DmabufMsg::Surface(DmabufSurface {
            generation: 1,
            width: 1280,
            height: 720,
            vk_format: 44,
            dxgi_format: 87,
            color_space: frame_ring::COLOR_SPACE_SRGB,
            drm_modifier: DRM_FORMAT_MOD_LINEAR,
            plane_count: 1,
            slot_count: 1,
            planes,
        });
        let payload = surface.encode();

        send_msg_with_fds(tx.as_raw_fd(), &payload, &[pipe_r]).expect("send_msg_with_fds");
        let (got_bytes, got_fds) = recv_msg_with_fds(rx.as_raw_fd()).expect("recv_msg_with_fds");
        assert_eq!(DmabufMsg::decode(&got_bytes), Some(surface));
        assert_eq!(got_fds.len(), 1);
        let received_r = got_fds[0];
        assert_ne!(received_r, pipe_r);

        // Verify the transferred fd refers to the same pipe by writing through pipe_w.
        let marker: [u8; 4] = *b"OK42";
        assert_eq!(
            unsafe { libc::write(pipe_w, marker.as_ptr() as *const libc::c_void, marker.len()) },
            4
        );
        let mut read_back = [0u8; 4];
        assert_eq!(
            unsafe { libc::read(received_r, read_back.as_mut_ptr() as *mut libc::c_void, read_back.len()) },
            4
        );
        assert_eq!(read_back, marker);

        unsafe {
            libc::close(received_r);
            libc::close(pipe_r);
            libc::close(pipe_w);
        }
    }

    #[test]
    fn try_recv_releases_drains_nonblocking_and_coalesced_frames() {
        let (client_stream, host_stream) = UnixStream::pair().expect("unix stream pair");
        client_stream.set_nonblocking(true).expect("nonblocking");
        let mut client = DmabufClient { stream: client_stream, recv_buf: Vec::new() };

        assert!(client.try_recv_releases().is_empty());

        let r0 = DmabufRelease { generation: 3, slot: 0 };
        let r1 = DmabufRelease { generation: 3, slot: 2 };
        send_msg_with_fds(host_stream.as_raw_fd(), &DmabufMsg::Release(r0).encode(), &[]).expect("host send r0");
        send_msg_with_fds(host_stream.as_raw_fd(), &DmabufMsg::Release(r1).encode(), &[]).expect("host send r1");

        let got = client.try_recv_releases();
        assert_eq!(got, vec![r0, r1]);
        assert!(client.try_recv_releases().is_empty());
    }
}
