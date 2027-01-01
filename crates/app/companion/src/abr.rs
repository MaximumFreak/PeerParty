//! VR-inspired Adaptive Bitrate (ABR) and latest-frame-only congestion controller.
//!
//! Combines delay-gradient / queueing-delay detection (similar to ALVR / Virtual Desktop
//! adaptive bitrate and WebRTC GCC) with AIMD rate control so Wi-Fi interference or
//! decoder spikes trigger an immediate backoff before buffers swell, while clean links
//! smoothly ramp up to full crystal-clear bitrate.

use std::time::{Duration, Instant};

use crate::config::{CompanionTelemetry, QualityPreset};

/// Periodic client telemetry feedback fields mirroring `MSG_TELEMETRY`.
#[derive(Clone, Copy, Debug)]
pub struct TelemetryInput {
    /// Measured RTT in microseconds.
    pub rtt_us: u32,
    /// Measured inter-arrival jitter in microseconds.
    pub jitter_us: u32,
    /// Smoothed client decode duration in microseconds.
    pub decode_us: u32,
    /// Smoothed client GPU render duration in microseconds.
    pub render_us: u32,
    /// Achieved client FPS multiplied by 10.
    pub fps_x10: u16,
    /// Frames dropped since last report.
    pub dropped: u16,
    /// Current client decoder queue depth.
    pub decode_queue: u8,
    /// Measured receive throughput in kbps.
    pub rx_kbps: u32,
}

/// Output directives computed by [`AbrController`] for the active video encoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AbrDecision {
    /// Target hardware encoder bitrate in kilobits per second.
    pub bitrate_kbps: u32,
    /// Target JPEG tile quality (`45..=92`) for the universal delta-tile encoder.
    pub tile_quality: u8,
    /// True when the encoder should immediately emit an IDR / full-refresh frame.
    pub force_keyframe: bool,
}

/// Real-time adaptive bitrate and frame pacing state for one companion link.
pub struct AbrController {
    preset: QualityPreset,
    target_bitrate_kbps: u32,
    tile_quality: u8,
    min_rtt_us: u32,
    min_rtt_at: Instant,
    ewma_rtt_us: f32,
    ewma_encode_us: f32,
    ewma_decode_us: f32,
    ewma_render_us: f32,
    achieved_fps: f32,
    wire_kbps: u32,
    dropped_frames: u32,
    target_fps: u32,
    last_frame_sent: Option<Instant>,
    last_adjust: Instant,
    pending_keyframe: bool,
    bytes_window: u64,
    bytes_window_start: Instant,
}

impl AbrController {
    /// Creates a fresh ABR controller configured for `preset` and `target_fps`.
    pub fn new(preset: QualityPreset, target_fps: u32) -> Self {
        let (_, start_kbps, _) = preset.bitrate_bounds_kbps();
        let (_, start_q, _) = preset.tile_quality_bounds();
        let now = Instant::now();
        Self {
            preset,
            target_bitrate_kbps: start_kbps,
            tile_quality: start_q,
            min_rtt_us: u32::MAX,
            min_rtt_at: now,
            ewma_rtt_us: 0.0,
            ewma_encode_us: 0.0,
            ewma_decode_us: 0.0,
            ewma_render_us: 0.0,
            achieved_fps: 0.0,
            wire_kbps: 0,
            dropped_frames: 0,
            target_fps: target_fps.clamp(30, 144),
            last_frame_sent: None,
            last_adjust: now,
            pending_keyframe: true,
            bytes_window: 0,
            bytes_window_start: now,
        }
    }

    /// Updates the quality preset and immediately clamps bitrate/tile quality to its bounds.
    pub fn set_preset(&mut self, preset: QualityPreset) {
        self.preset = preset;
        let (min_b, _, max_b) = preset.bitrate_bounds_kbps();
        let (min_q, _, max_q) = preset.tile_quality_bounds();
        self.target_bitrate_kbps = self.target_bitrate_kbps.clamp(min_b, max_b);
        self.tile_quality = self.tile_quality.clamp(min_q, max_q);
        self.pending_keyframe = true;
    }

    /// Updates the target stream frame rate from the companion display's refresh rate.
    pub fn set_target_fps(&mut self, fps: u32) {
        self.target_fps = fps.clamp(30, 144);
    }

    /// Requests an immediate keyframe on the next encode cycle (e.g. after PLI or resize).
    pub fn request_keyframe(&mut self) {
        self.pending_keyframe = true;
    }

    /// Returns `true` when enough time has elapsed since the previous encoded frame to
    /// match the companion's refresh cadence without piling frames into Wi-Fi buffers.
    pub fn ready_for_frame(&self, now: Instant) -> bool {
        self.next_frame_wait(now).is_zero()
    }

    /// Returns how long until the next encoded frame slot opens (`Duration::ZERO` if ready now).
    pub fn next_frame_wait(&self, now: Instant) -> Duration {
        let Some(last) = self.last_frame_sent else {
            return Duration::ZERO;
        };
        // Allow 10% phase slack so game VBlanks slightly faster than nominal Hz don't drop every other frame.
        let min_gap =
            Duration::from_micros((900_000 / u64::from(self.target_fps.max(1))).max(4_000));
        min_gap.saturating_sub(now.saturating_duration_since(last))
    }

    /// Records a completed encode + wire transmit and updates smoothed encode/throughput metrics.
    pub fn note_frame_sent(&mut self, encode_us: u32, wire_bytes: usize, now: Instant) {
        self.last_frame_sent = Some(now);
        self.ewma_encode_us = ewma(self.ewma_encode_us, encode_us as f32, 0.2);
        self.bytes_window = self.bytes_window.saturating_add(wire_bytes as u64);
        let elapsed = now.saturating_duration_since(self.bytes_window_start);
        if elapsed >= Duration::from_millis(500) {
            let secs = elapsed.as_secs_f64().max(0.001);
            self.wire_kbps = ((self.bytes_window as f64 * 8.0) / (secs * 1000.0)) as u32;
            self.bytes_window = 0;
            self.bytes_window_start = now;
        }
    }

    /// Signals host-side socket backpressure (TCP send queue full / slow write) so ABR backs
    /// off immediately without waiting for client telemetry.
    pub fn note_send_backpressure(&mut self) {
        self.dropped_frames = self.dropped_frames.saturating_add(1);
        self.backoff();
    }

    /// Incorporates a periodic client telemetry report (`MSG_TELEMETRY`) and updates ABR targets.
    pub fn on_telemetry(&mut self, t: TelemetryInput) {
        let now = Instant::now();
        if t.rtt_us > 0 {
            if t.rtt_us < self.min_rtt_us
                || now.saturating_duration_since(self.min_rtt_at) > Duration::from_secs(15)
            {
                self.min_rtt_us = t.rtt_us;
                self.min_rtt_at = now;
            }
            self.ewma_rtt_us = ewma(self.ewma_rtt_us, t.rtt_us as f32, 0.25);
        }
        self.ewma_decode_us = ewma(self.ewma_decode_us, t.decode_us as f32, 0.25);
        self.ewma_render_us = ewma(self.ewma_render_us, t.render_us as f32, 0.25);
        self.achieved_fps = f32::from(t.fps_x10) / 10.0;
        if t.rx_kbps > 0 {
            self.wire_kbps = t.rx_kbps;
        }
        self.dropped_frames = self.dropped_frames.saturating_add(u32::from(t.dropped));

        let queue_delay_us = t.rtt_us.saturating_sub(self.min_rtt_us);
        let threshold = self.preset.delay_threshold_us();
        let congested = queue_delay_us > threshold
            || t.jitter_us > threshold
            || t.decode_queue >= 2
            || t.dropped > 0;

        if congested {
            self.backoff();
            self.last_adjust = now;
        } else if now.saturating_duration_since(self.last_adjust) >= Duration::from_millis(250)
            && queue_delay_us < threshold / 2
            && t.decode_queue <= 1
        {
            self.ramp_up();
            self.last_adjust = now;
        }
    }

    /// Consumes the current encoding decision (clearing any one-shot `force_keyframe` flag).
    pub fn next_decision(&mut self) -> AbrDecision {
        let force_keyframe = std::mem::take(&mut self.pending_keyframe);
        AbrDecision {
            bitrate_kbps: self.target_bitrate_kbps,
            tile_quality: self.tile_quality,
            force_keyframe,
        }
    }

    /// Returns a UI-friendly snapshot of live glass-to-glass latency and throughput metrics.
    pub fn telemetry(&self) -> CompanionTelemetry {
        CompanionTelemetry {
            rtt_ms: self.ewma_rtt_us / 1000.0,
            encode_ms: self.ewma_encode_us / 1000.0,
            decode_ms: self.ewma_decode_us / 1000.0,
            render_ms: self.ewma_render_us / 1000.0,
            fps: self.achieved_fps,
            bitrate_kbps: self.target_bitrate_kbps,
            wire_kbps: self.wire_kbps,
            dropped_frames: self.dropped_frames,
        }
    }

    fn backoff(&mut self) {
        let (min_b, _, _) = self.preset.bitrate_bounds_kbps();
        let (min_q, _, _) = self.preset.tile_quality_bounds();
        self.target_bitrate_kbps =
            ((self.target_bitrate_kbps as u64 * 72) / 100).max(u64::from(min_b)) as u32;
        self.tile_quality = self.tile_quality.saturating_sub(7).max(min_q);
    }

    fn ramp_up(&mut self) {
        let (_, _, max_b) = self.preset.bitrate_bounds_kbps();
        let (_, _, max_q) = self.preset.tile_quality_bounds();
        self.target_bitrate_kbps = self.target_bitrate_kbps.saturating_add(600).min(max_b);
        self.tile_quality = self.tile_quality.saturating_add(2).min(max_q);
    }
}

fn ewma(prev: f32, sample: f32, alpha: f32) -> f32 {
    if prev == 0.0 {
        sample
    } else {
        prev * (1.0 - alpha) + sample * alpha
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aimd_backs_off_on_queue_delay_and_ramps_on_clean_link() {
        let mut abr = AbrController::new(QualityPreset::Balanced, 60);
        let d0 = abr.next_decision();
        assert!(d0.force_keyframe);
        let start_b = d0.bitrate_kbps;

        // Baseline clean RTT = 3 ms, then sudden 18 ms spike (15 ms queueing delay).
        abr.on_telemetry(TelemetryInput {
            rtt_us: 3_000,
            jitter_us: 400,
            decode_us: 1_500,
            render_us: 800,
            fps_x10: 600,
            dropped: 0,
            decode_queue: 0,
            rx_kbps: 12_000,
        });
        abr.on_telemetry(TelemetryInput {
            rtt_us: 18_000,
            jitter_us: 2_000,
            decode_us: 2_000,
            render_us: 900,
            fps_x10: 580,
            dropped: 1,
            decode_queue: 2,
            rx_kbps: 12_000,
        });
        let d1 = abr.next_decision();
        assert!(!d1.force_keyframe);
        assert!(d1.bitrate_kbps < start_b);
        assert!(d1.tile_quality < d0.tile_quality);

        // Simulate time elapsed and clean link recovery.
        abr.last_adjust = Instant::now() - Duration::from_secs(1);
        abr.on_telemetry(TelemetryInput {
            rtt_us: 3_200,
            jitter_us: 300,
            decode_us: 1_400,
            render_us: 700,
            fps_x10: 600,
            dropped: 0,
            decode_queue: 0,
            rx_kbps: 10_000,
        });
        let d2 = abr.next_decision();
        assert!(d2.bitrate_kbps > d1.bitrate_kbps);
    }

    #[test]
    fn set_preset_clamps_without_wiping_congestion_backoff() {
        let mut abr = AbrController::new(QualityPreset::Balanced, 60);
        let (_, start_b, _) = QualityPreset::Balanced.bitrate_bounds_kbps();
        let (_, start_q, _) = QualityPreset::Balanced.tile_quality_bounds();
        let (min_b, _, max_b) = QualityPreset::Balanced.bitrate_bounds_kbps();
        let (min_q, _, max_q) = QualityPreset::Balanced.tile_quality_bounds();

        // Force congestion backoff well below the preset starting target.
        abr.target_bitrate_kbps = min_b;
        abr.tile_quality = min_q;
        assert!(abr.target_bitrate_kbps < start_b);
        assert!(abr.tile_quality < start_q);

        // Switching to the same preset (or another covering the backed-off value)
        // must NOT jump bitrate/quality back up to start_b/start_q.
        abr.set_preset(QualityPreset::Balanced);
        let d = abr.next_decision();
        assert!(d.force_keyframe);
        assert_eq!(d.bitrate_kbps, min_b);
        assert_eq!(d.tile_quality, min_q);

        // Exceeding the new preset's max must still clamp down.
        let (low_min_b, _, low_max_b) = QualityPreset::UltraLowLatency.bitrate_bounds_kbps();
        let (low_min_q, _, low_max_q) = QualityPreset::UltraLowLatency.tile_quality_bounds();
        abr.target_bitrate_kbps = max_b.max(low_max_b.saturating_add(500));
        abr.tile_quality = max_q.max(low_max_q.saturating_add(5));
        abr.set_preset(QualityPreset::UltraLowLatency);
        let d2 = abr.next_decision();
        assert_eq!(d2.bitrate_kbps, low_max_b);
        assert_eq!(d2.tile_quality, low_max_q);

        // Below the new preset's min clamps up to min_b/min_q (not start_b/start_q).
        abr.target_bitrate_kbps = 0;
        abr.tile_quality = 0;
        abr.set_preset(QualityPreset::UltraLowLatency);
        let d3 = abr.next_decision();
        assert_eq!(d3.bitrate_kbps, low_min_b);
        assert_eq!(d3.tile_quality, low_min_q);
    }
}
