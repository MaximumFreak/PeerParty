//! Unix IPC command handle, `InstancePlatform`, and shared-memory/file block helpers.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;

use peerparty_display::desktop::{self, Rect};
use peerparty_gfx::{frame, ring};
use peerparty_input::input_hub::InputBlock;
use peerparty_protocol::ipc::HostMsg;
use peerparty_protocol::transport::IpcEndpoint;

use super::crate_exports;
use crate::compositor::CompositorWindow;
use crate::instance::Viewport;
use crate::pipe::{Pipe, WriterCmd};
use crate::session_launch::SessionLaunch;

/// Commands to the hook from another thread than the one reading `rx` (Linux's
/// `--invite`, backend/linux/control.rs).
pub struct Commands {
    tx: SyncSender<WriterCmd>,
    connected_id: Arc<AtomicU64>,
}

impl Commands {
    /// Sends `msg` to the newest connection; whether there is one.
    pub fn send(&self, msg: &HostMsg) -> bool {
        let connected = self.connected_id.load(Ordering::Acquire) != 0;
        connected && self.tx.try_send(WriterCmd::Send(msg.to_line())).is_ok()
    }
}

impl Pipe {
    /// A handle for sending commands from another thread.
    pub fn commands(&self) -> Commands {
        Commands {
            tx: self.tx.clone(),
            connected_id: self.platform.connected_id.clone(),
        }
    }
}

pub(crate) struct InstancePlatform {
    /// Original Linux host PID spawned for this copy (preserved even when a Proton/Wine
    /// hook later reports its Windows PID via `follow_pid`).
    pub(crate) launch_pid: u32,
    /// Zero-copy DMA-BUF receiver for this copy on Linux/Unix (if active).
    pub(crate) dmabuf: Option<Arc<crate_exports::dmabuf::DmabufReceiver>>,
}

impl InstancePlatform {
    pub(crate) fn new(pid: u32) -> Self {
        Self {
            launch_pid: pid,
            dmabuf: None,
        }
    }

    pub(crate) fn detached() -> Self {
        Self {
            launch_pid: 0,
            dmabuf: None,
        }
    }

    pub(crate) fn launch_pid(&self) -> u32 {
        self.launch_pid
    }

    pub(crate) fn active_perf_pid(&self, pid: u32) -> u32 {
        if self.launch_pid != 0 {
            self.launch_pid
        } else {
            pid
        }
    }

    pub(crate) fn has_dmabuf_surface(&self) -> bool {
        self.dmabuf.as_ref().is_some_and(|d| d.surface().is_some())
    }

    pub(crate) fn take_from_launch(&mut self, launch: &mut SessionLaunch) {
        self.dmabuf = launch.dmabuf.take();
    }

    pub(crate) fn attach_dmabuf(
        &self,
        comp: Option<&mut CompositorWindow>,
        slot: usize,
        draws: bool,
        ring: &Option<Arc<ring::RingBlock>>,
    ) {
        if draws
            && let Some(dmabuf) = self.dmabuf.clone()
            && let Some(comp) = comp
        {
            comp.set_dmabuf(slot, Some(dmabuf), ring.clone());
        }
    }
}

pub(crate) fn prefer_viewport_game_rect(viewport: Option<&Viewport>) -> Option<Rect> {
    let v = viewport.filter(|v| v.width > 100 && v.height > 100)?;
    let (w, h) = (
        i32::try_from(v.width).unwrap_or(i32::MAX),
        i32::try_from(v.height).unwrap_or(i32::MAX),
    );
    Some(Rect {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    })
}

pub(crate) fn create_ring_block(pid: u32, pixels: bool) -> Option<Arc<ring::RingBlock>> {
    if pixels {
        ring::RingBlock::create_file(&desktop::frame_dir(), pid)
    } else {
        None
    }
}

pub(crate) fn create_frame_shared(
    endpoint: &IpcEndpoint,
    pid: u32,
    pixels: usize,
) -> Option<frame::Shared> {
    match endpoint {
        IpcEndpoint::TcpToken { .. } => {
            frame::Shared::create_file(&desktop::frame_dir(), pid, pixels)
        }
        IpcEndpoint::WinPipe { .. } => None,
    }
}

pub(crate) fn create_input_block(endpoint: &IpcEndpoint, pid: u32) -> Option<InputBlock> {
    match endpoint {
        IpcEndpoint::TcpToken { .. } => InputBlock::create_file(&desktop::frame_dir(), pid),
        IpcEndpoint::WinPipe { .. } => None,
    }
}

pub(crate) fn create_input_block_for_slot(endpoint: &IpcEndpoint, slot: u32) -> Option<InputBlock> {
    match endpoint {
        IpcEndpoint::TcpToken { .. } => {
            InputBlock::create_file_for_slot(&desktop::frame_dir(), slot)
        }
        IpcEndpoint::WinPipe { .. } => None,
    }
}
