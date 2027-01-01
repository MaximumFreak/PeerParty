//! Windows winmm waveIn/waveOut FFI bindings, endpoint lookup, and buffer helpers.

use super::super::*;

#[repr(C)]
pub(super) struct WaveHdr {
    pub(super) data: *mut u8,
    pub(super) buffer_length: u32,
    pub(super) bytes_recorded: u32,
    pub(super) user: usize,
    pub(super) flags: u32,
    pub(super) loops: u32,
    pub(super) next: usize,
    pub(super) reserved: usize,
}

#[link(name = "winmm")]
unsafe extern "system" {
    pub(super) fn waveInOpen(
        h: *mut usize,
        dev: u32,
        fmt: *const WaveFormatEx,
        cb: usize,
        inst: usize,
        flags: u32,
    ) -> u32;
    pub(super) fn waveInPrepareHeader(h: usize, hdr: *mut WaveHdr, size: u32) -> u32;
    pub(super) fn waveInUnprepareHeader(h: usize, hdr: *mut WaveHdr, size: u32) -> u32;
    pub(super) fn waveInAddBuffer(h: usize, hdr: *mut WaveHdr, size: u32) -> u32;
    pub(super) fn waveInStart(h: usize) -> u32;
    pub(super) fn waveInReset(h: usize) -> u32;
    pub(super) fn waveInClose(h: usize) -> u32;
    pub(super) fn waveOutOpen(
        h: *mut usize,
        dev: u32,
        fmt: *const WaveFormatEx,
        cb: usize,
        inst: usize,
        flags: u32,
    ) -> u32;
    pub(super) fn waveOutPrepareHeader(h: usize, hdr: *mut WaveHdr, size: u32) -> u32;
    pub(super) fn waveOutUnprepareHeader(h: usize, hdr: *mut WaveHdr, size: u32) -> u32;
    pub(super) fn waveOutWrite(h: usize, hdr: *mut WaveHdr, size: u32) -> u32;
    pub(super) fn waveOutReset(h: usize) -> u32;
    pub(super) fn waveOutClose(h: usize) -> u32;
    fn waveInGetNumDevs() -> u32;
    fn waveInMessage(h: usize, msg: u32, a: usize, b: usize) -> u32;
    fn waveOutMessage(h: usize, msg: u32, a: usize, b: usize) -> u32;
    fn waveOutGetNumDevs() -> u32;
}

fn eq_utf16_ignore_ascii_case(units: &[u16], target: &str) -> bool {
    let mut a = units.iter().copied();
    let mut b = target.encode_utf16();
    loop {
        match (a.next(), b.next()) {
            (None, None) => return true,
            (Some(x), Some(y)) => {
                let lx = if x <= 0x7f {
                    u16::from((x as u8).to_ascii_lowercase())
                } else {
                    x
                };
                let ly = if y <= 0x7f {
                    u16::from((y as u8).to_ascii_lowercase())
                } else {
                    y
                };
                if lx != ly {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

/// The waveIn / waveOut number of endpoint `id` (DRV_QUERYFUNCTIONINSTANCEID gives
/// each wave device's endpoint id).
pub(in super::super) fn wave_index(output: bool, id: &str) -> Option<u32> {
    const QUERY_ID: u32 = 0x0800 + 17;
    const QUERY_ID_SIZE: u32 = 0x0800 + 18;
    let message = |dev: u32, msg: u32, a: usize, b: usize| {
        // SAFETY: `waveInMessage`/`waveOutMessage` are called with a valid device index and caller-owned buffer/size pointers.
        unsafe {
            if output {
                waveOutMessage(dev as usize, msg, a, b)
            } else {
                waveInMessage(dev as usize, msg, a, b)
            }
        }
    };
    let count = if output {
        output_count()
    } else {
        input_count()
    };
    let mut stack = [0u16; 256];
    let mut heap: Vec<u16> = Vec::new();
    (0..count).find(|&dev| {
        let mut size = 0u32;
        if message(dev, QUERY_ID_SIZE, &mut size as *mut u32 as usize, 0) != 0
            || !(2..=4096).contains(&size)
        {
            return false;
        }
        // Rounded up: an odd byte count mustn't let the driver write past the end.
        let needed = (size as usize).div_ceil(2);
        let buf: &mut [u16] = if let Some(s) = stack.get_mut(..needed) {
            s.fill(0);
            s
        } else {
            heap.clear();
            heap.resize(needed, 0);
            heap.as_mut_slice()
        };
        if message(dev, QUERY_ID, buf.as_mut_ptr() as usize, size as usize) != 0 {
            return false;
        }
        let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        let slice = buf.get(..n).unwrap_or(buf);
        eq_utf16_ignore_ascii_case(slice, id)
    })
}

/// The wave device to open for an endpoint (the communications default when Windows
/// can't say which one it is).
pub(super) fn wave_device(output: bool, ep: Option<&Endpoint>) -> u32 {
    ep.and_then(|e| wave_index(output, &e.id))
        .unwrap_or_else(|| communications(output))
}

pub(super) fn label(ep: Option<&Endpoint>) -> String {
    ep.map_or_else(
        || "the communications default".to_string(),
        |e| format!("'{}'", e.name),
    )
}

/// The endpoints the devices should be on now: [microphone, speakers].
pub(super) fn targets() -> [Option<Endpoint>; 2] {
    [endpoints::effective(false), endpoints::effective(true)]
}

/// How often an open device checks whether it should move.
pub(super) const RECHECK: Duration = Duration::from_millis(250);

/// The speakers open now: Some(endpoint id, or None for the communications
/// default by number), None while closed.
pub(in super::super) static SPEAKERS_OPEN: Mutex<Option<Option<String>>> =
    Mutex::new("voice.speakers_open", None);

/// The communications default device (Sound settings), where voice chat belongs and
/// where the echo canceller listens; the default device if Windows won't say.
fn communications(output: bool) -> u32 {
    const DRVM_MAPPER_CONSOLEVOICECOM_GET: u32 = 0x2000 + 23;
    let (mut id, mut status) = (WAVE_MAPPER, 0u32);
    let (a, b) = (
        &mut id as *mut u32 as usize,
        &mut status as *mut u32 as usize,
    );
    let r = if output {
        // SAFETY: `a` and `b` point to valid local `u32` variables for `DRVM_MAPPER_CONSOLEVOICECOM_GET`.
        unsafe { waveOutMessage(WAVE_MAPPER as usize, DRVM_MAPPER_CONSOLEVOICECOM_GET, a, b) }
    } else {
        // SAFETY: `a` and `b` point to valid local `u32` variables for `DRVM_MAPPER_CONSOLEVOICECOM_GET`.
        unsafe { waveInMessage(WAVE_MAPPER as usize, DRVM_MAPPER_CONSOLEVOICECOM_GET, a, b) }
    };
    if r == 0 { id } else { WAVE_MAPPER }
}

pub(in super::super) fn input_count() -> u32 {
    // SAFETY: `waveInGetNumDevs` takes no arguments and is safe to call on Windows.
    unsafe { waveInGetNumDevs() }
}

pub(in super::super) fn output_count() -> u32 {
    // SAFETY: `waveOutGetNumDevs` takes no arguments and is safe to call on Windows.
    unsafe { waveOutGetNumDevs() }
}

const WAVE_MAPPER: u32 = u32::MAX;
pub(super) const CALLBACK_EVENT: u32 = 0x0005_0000;
pub(super) const WHDR_DONE: u32 = 1;
const BUFFERS: usize = 4;
pub(super) const HDR: u32 = std::mem::size_of::<WaveHdr>() as u32;

/// Auto-reset Win32 event passed to `waveInOpen`/`waveOutOpen` (`CALLBACK_EVENT`),
/// automatically closed on drop (always after `waveInClose`/`waveOutClose`).
pub(super) struct EventHandle(windows_sys::Win32::Foundation::HANDLE);

impl EventHandle {
    pub(super) fn new() -> Option<Self> {
        // SAFETY: Creates an unnamed auto-reset event with default security attributes.
        let h = unsafe {
            windows_sys::Win32::System::Threading::CreateEventW(
                std::ptr::null(),
                0,
                0,
                std::ptr::null(),
            )
        };
        (!h.is_null()).then_some(Self(h))
    }

    pub(super) fn raw(&self) -> usize {
        self.0 as usize
    }

    pub(super) fn wait(&self, timeout: Duration) {
        let ms = timeout.as_millis().min(u32::MAX as u128) as u32;
        // SAFETY: `self.0` is a valid live Win32 event handle owned by `self`.
        unsafe {
            windows_sys::Win32::System::Threading::WaitForSingleObject(self.0, ms);
        }
    }
}

impl Drop for EventHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid Win32 handle owned exclusively by `self` and closed once on drop.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

/// 16 kHz 16-bit PCM: mono for the microphone, stereo for the speakers.
pub(super) fn format(channels: u16) -> WaveFormatEx {
    WaveFormatEx {
        format_tag: 1, // WAVE_FORMAT_PCM
        channels,
        samples_per_sec: DEVICE_RATE,
        avg_bytes_per_sec: DEVICE_RATE * 2 * channels as u32,
        block_align: 2 * channels,
        bits_per_sample: 16,
        cb_size: 0,
    }
}

pub(super) struct Buffers {
    pub(super) hdrs: Box<[WaveHdr; BUFFERS]>,
    _data: Vec<Vec<i16>>,
}

/// Buffers of `samples` 16-bit samples each.
pub(super) fn buffers(samples: usize) -> Buffers {
    let mut data: Vec<Vec<i16>> = (0..BUFFERS).map(|_| vec![0i16; samples]).collect();
    let mut data_ptrs = data.iter_mut().map(|v| v.as_mut_ptr() as *mut u8);
    let hdrs = Box::new(std::array::from_fn(|_| WaveHdr {
        data: data_ptrs.next().unwrap_or(std::ptr::null_mut()),
        buffer_length: (samples * 2) as u32,
        bytes_recorded: 0,
        user: 0,
        flags: 0,
        loops: 0,
        next: 0,
        reserved: 0,
    }));
    Buffers { hdrs, _data: data }
}
