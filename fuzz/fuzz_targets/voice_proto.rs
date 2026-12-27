#![no_main]

use libfuzzer_sys::fuzz_target;
use peerparty_core::PeerId;
use peerparty_hook_voice::{Opus, decode_audio, pan_gains, resample, to_device, to_stereo};

fuzz_target!(|data: &[u8]| {
    if let Some(frame) = decode_audio(data) {
        let _ = to_device(&frame);
        let _ = to_stereo(&frame);
        let _ = resample(&frame, 48_000);
    }
    let mut opus = Opus::default();
    let _ = opus.decode(PeerId([1; 16]), data);
    if let Some(chunk) = data.get(..4) {
        let pan = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let _ = pan_gains(pan);
    }
});
