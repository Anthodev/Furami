//! Experimental PCM transport between independently clocked process callbacks.
//! Both ends use 48 kHz interleaved stereo f32; this is not either graph's rate.
//! Create one pair per session off the RT threads, then give one end to each
//! callback. Keep endpoint creation/destruction and graph control off RT.
//! Treat an oversized callback as a configuration error and retire the pair;
//! only clock skew and ordinary queue starvation/overflow recover in place.
//! Drops and silence/restart transitions are abrupt; anti-click fades are not
//! implemented in this test bridge.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};

const FILL_FILTER_BLOCKS: f64 = 8.0;
const MAX_BLOCK_FRAMES: usize = 8192;
const MAX_CORRECTION: f64 = 0.005;

pub(crate) type Frame = [f32; 2];

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CaptureStatus {
    Queued,
    Overrun,
    Oversized,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PlaybackStatus {
    Playing,
    Priming,
    Underrun,
    Overrun,
    Oversized,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PlaybackReport {
    pub(crate) status: PlaybackStatus,
    /// Frames from capture. The remainder of the output is always silence.
    pub(crate) written: usize,
    /// Queued frames lost to underrun/overrun recovery, not rejected capture blocks.
    pub(crate) discarded: usize,
}

impl PlaybackReport {
    fn silence(output: &mut [Frame], status: PlaybackStatus, discarded: usize) -> Self {
        output.fill([0.0; 2]);
        Self {
            status,
            written: 0,
            discarded,
        }
    }
}

// One writer per cursor; keep capture and playback publications apart.
#[repr(align(64))]
struct Cursor(AtomicUsize);

struct Shared {
    read: Cursor,
    write: Cursor,
    overrun: AtomicBool,
    frames: Box<[AtomicU64]>,
    quantum: usize,
    capacity: usize,
}

impl Shared {
    fn slot(&self, cursor: usize) -> &AtomicU64 {
        // A power-of-two address space also works when the cursors wrap.
        &self.frames[cursor & (self.frames.len() - 1)]
    }

    fn frame(&self, cursor: usize) -> Frame {
        let packed = self.slot(cursor).load(Ordering::Relaxed);
        [
            f32::from_bits(packed as u32),
            f32::from_bits((packed >> 32) as u32),
        ]
    }
}

pub(crate) struct CaptureEnd {
    shared: Arc<Shared>,
    write: usize,
}

pub(crate) struct PlaybackEnd {
    shared: Arc<Shared>,
    read: usize,
    priming: bool,
    fraction: f64,
    filtered_error: f64,
}

/// `quantum` is the negotiated upper bound on callback frames at either end,
/// including any variation between callbacks. A larger callback requires a
/// new pair, even when it fits the off-RT allocation ceiling.
/// Only the quantum determines the queue capacity and the drift/prefill scale.
pub(crate) fn stereo_bridge(
    allocation_ceiling: usize,
    quantum: usize,
) -> Option<(CaptureEnd, PlaybackEnd)> {
    if !(1..=MAX_BLOCK_FRAMES).contains(&allocation_ceiling)
        || !(1..=allocation_ceiling).contains(&quantum)
    {
        return None;
    }
    // Budget callback ordering swings plus interpolation headroom. This
    // logical limit applies even when the physical ring rounds up further.
    let capacity = 4 * quantum + 2;
    let frames = (0..capacity.next_power_of_two())
        .map(|_| AtomicU64::new(0))
        .collect();
    let shared = Arc::new(Shared {
        read: Cursor(AtomicUsize::new(0)),
        write: Cursor(AtomicUsize::new(0)),
        overrun: AtomicBool::new(false),
        frames,
        quantum,
        capacity,
    });
    let capture = CaptureEnd {
        shared: Arc::clone(&shared),
        write: 0,
    };
    let playback = PlaybackEnd {
        shared,
        read: 0,
        priming: true,
        fraction: 0.0,
        filtered_error: 0.0,
    };
    Some((capture, playback))
}

impl CaptureEnd {
    /// Append the entire block or reject it. No waiting, allocation or I/O.
    pub(crate) fn push(&mut self, input: &[Frame]) -> CaptureStatus {
        if input.len() > self.shared.quantum {
            return CaptureStatus::Oversized;
        }
        if input.is_empty() {
            return CaptureStatus::Queued;
        }
        if self.shared.overrun.load(Ordering::Acquire) {
            return CaptureStatus::Overrun;
        }
        let read = self.shared.read.0.load(Ordering::Acquire);
        let occupied = self.write.wrapping_sub(read);
        if input.len() > self.shared.capacity - occupied {
            // Don't append post-gap PCM until playback has discarded the old
            // queue and released the flag. This also keeps an xrun from making
            // two discontinuous regions appear adjacent to the resampler.
            self.shared.overrun.store(true, Ordering::Release);
            return CaptureStatus::Overrun;
        }
        for &[left, right] in input {
            let frame = u64::from(left.to_bits()) | (u64::from(right.to_bits()) << 32);
            self.shared.slot(self.write).store(frame, Ordering::Relaxed);
            self.write = self.write.wrapping_add(1);
        }
        self.shared.write.0.store(self.write, Ordering::Release);
        CaptureStatus::Queued
    }
}

impl PlaybackEnd {
    /// Fill the requested block. The input snapshot can't change under this
    /// callback: capture only reuses slots after our read cursor is published.
    pub(crate) fn render(&mut self, output: &mut [Frame]) -> PlaybackReport {
        let quantum = self.shared.quantum;
        if output.len() > quantum {
            return PlaybackReport::silence(output, PlaybackStatus::Oversized, 0);
        }
        if output.is_empty() {
            let state = if self.priming {
                PlaybackStatus::Priming
            } else {
                PlaybackStatus::Playing
            };
            return PlaybackReport::silence(output, state, 0);
        }

        // If we see the flag, the writer is paused and its last publication
        // precedes the acquired flag. If we miss it, finish this snapshot and
        // acknowledge on the next nonempty render instead.
        let overrun = self.shared.overrun.load(Ordering::Acquire);
        let write = self.shared.write.0.load(Ordering::Acquire);
        let mut available = write.wrapping_sub(self.read);
        if overrun {
            self.priming = true;
            self.reset_correction();
            self.read = write;
            self.shared.read.0.store(write, Ordering::Release);
            // Publish the drained cursor before allowing capture to resume.
            self.shared.overrun.store(false, Ordering::Release);
            return PlaybackReport::silence(output, PlaybackStatus::Overrun, available);
        }

        let prefill = output.len() + quantum + 1; // one quantum and a lookahead frame
        let starting = self.priming;
        if starting && available < prefill {
            return PlaybackReport::silence(output, PlaybackStatus::Priming, 0);
        }
        self.priming = false;

        // A whole capture block can change sides at clock crossover.
        // Treat occupancy as a drift signal, never as grounds to skip PCM:
        // the bounded queue already reports real overruns explicitly.
        if !starting {
            // Center on a 1.5-quantum reserve, smoothing over a fixed amount
            // of playback work. Do not train on the first snapshot after a gap.
            let quantum = quantum as f64;
            let error = (available as f64 - prefill as f64) / quantum - 0.5;
            let elapsed = output.len() as f64;
            self.filtered_error +=
                elapsed / (FILL_FILTER_BLOCKS * quantum + elapsed) * (error - self.filtered_error);
        }
        let correction =
            (2.0 * MAX_CORRECTION * self.filtered_error).clamp(-MAX_CORRECTION, MAX_CORRECTION);
        let step = 1.0 + correction;

        let mut written = 0;
        for out in output.iter_mut() {
            if available < 2 {
                break;
            }
            let start = self.shared.frame(self.read);
            *out = if self.fraction == 0.0 {
                start
            } else {
                let end = self.shared.frame(self.read.wrapping_add(1));
                let fraction = self.fraction as f32;
                [
                    start[0] + (end[0] - start[0]) * fraction,
                    start[1] + (end[1] - start[1]) * fraction,
                ]
            };

            let position = self.fraction + step;
            // A step within ±0.5% of one consumes at most two frames.
            let advance = position as usize;
            self.fraction = position - advance as f64;
            self.read = self.read.wrapping_add(advance);
            available -= advance;
            written += 1;
        }

        let (status, discarded) = if written == output.len() {
            (PlaybackStatus::Playing, 0)
        } else {
            output[written..].fill([0.0; 2]);
            self.priming = true;
            self.reset_correction();
            self.read = write;
            (PlaybackStatus::Underrun, available)
        };
        self.shared.read.0.store(self.read, Ordering::Release);
        PlaybackReport {
            status,
            written,
            discarded,
        }
    }

    fn reset_correction(&mut self) {
        self.fraction = 0.0;
        self.filtered_error = 0.0;
    }
}

#[cfg(test)]
#[path = "bridge_tests.rs"]
mod tests;
