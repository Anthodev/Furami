//! Test-only owner for two native PipeWire streams and their PCM bridge.
//! Built by native_canary.py, not linked to Furami or required by its packages.

use std::{
    ffi::{CStr, c_char, c_int, c_void},
    io,
    ptr::NonNull,
    slice,
};

use crate::pipewire_bridge::{CaptureEnd, Frame, PlaybackEnd, PlaybackStatus, stereo_bridge};

#[repr(C)]
struct Callbacks {
    capture: unsafe extern "C" fn(*mut c_void, *const Frame, usize) -> bool,
    playback: unsafe extern "C" fn(*mut c_void, *mut Frame, usize) -> bool,
}

#[repr(C)]
struct Properties {
    capture_media: *const c_char,
    playback_media: *const c_char,
    parking: *const c_char,
    rate: *const c_char,
    fixed_playback: bool,
}

pub(super) struct Labels<'a> {
    pub capture_media: &'a CStr,
    pub playback_media: &'a CStr,
    pub parking: &'a CStr,
    pub rate: &'a CStr,
}

unsafe extern "C" {
    fn furami_native_open(
        remote: *const c_char,
        application: *const c_char,
        capture: *const c_char,
        playback: *const c_char,
        source_serial: *const c_char,
        properties: *const Properties,
        callbacks: *const Callbacks,
        state: *mut c_void,
        error: *mut c_int,
    ) -> *mut c_void;
    #[cfg(audible_owner)]
    fn furami_native_arm(owner: *mut c_void) -> c_int;
    fn furami_native_close(owner: *mut c_void);
    fn furami_native_dispatch(owner: *mut c_void, timeout_ms: c_int) -> c_int;
}

#[derive(Debug, Default)]
pub(super) struct Stats {
    pub(super) capture_max: usize,
    pub(super) playback_max: usize,
    pub(super) frames_played: u64,
    pub(super) underruns: u64,
}

struct Pcm {
    capture: CaptureEnd,
    playback: PlaybackEnd,
    quantum: usize,
    silence: Box<[Frame]>,
    admitted: bool,
    stats: Stats,
}

impl Pcm {
    fn new(quantum: usize) -> io::Result<Self> {
        // This is a declared ceiling for this pair, not a PipeWire graph setting.
        let (capture, playback) = stereo_bridge(quantum, quantum)
            .ok_or_else(|| io::Error::other("invalid PCM quantum ceiling"))?;
        Ok(Self {
            capture,
            playback,
            quantum,
            silence: vec![[0.0; 2]; quantum].into_boxed_slice(),
            admitted: false,
            stats: Stats::default(),
        })
    }
}

/// The C shim lends complete, aligned, mapped interleaved frames for the
/// duration of the call, or passes null for a chunk of silence. Both callbacks
/// are serialized on the owner loop, never dispatched from a data loop.
unsafe extern "C" fn capture(state: *mut c_void, frames: *const Frame, count: usize) -> bool {
    // SAFETY: NativeTransport boxed this Pcm before registering callbacks.
    // The owner loop is exclusive and no callback re-enters it.
    let pcm = unsafe { &mut *state.cast::<Pcm>() };
    pcm.stats.capture_max = pcm.stats.capture_max.max(count);
    if count > pcm.quantum {
        return false;
    }
    if !pcm.admitted {
        return true;
    }
    let input = if frames.is_null() {
        &pcm.silence[..count]
    } else {
        // SAFETY: the C shim validated the span; the bound above makes it small.
        // Every bit pattern of f32 is valid.
        unsafe { slice::from_raw_parts(frames, count) }
    };
    pcm.capture.push(input);
    true
}

unsafe extern "C" fn playback(state: *mut c_void, frames: *mut Frame, count: usize) -> bool {
    // SAFETY: same owner-loop and boxed lifetime as capture.
    let pcm = unsafe { &mut *state.cast::<Pcm>() };
    pcm.stats.playback_max = pcm.stats.playback_max.max(count);
    if count > pcm.quantum {
        return false;
    }
    // SAFETY: the C shim lends writable, mapped, aligned output storage, but
    // old memory need not contain initialized samples. Initialize it before
    // forming a &mut [Frame].
    unsafe { frames.write_bytes(0, count) };
    if !pcm.admitted {
        return true;
    }
    let output = unsafe { slice::from_raw_parts_mut(frames, count) };
    let report = pcm.playback.render(output);
    pcm.stats.frames_played = pcm
        .stats
        .frames_played
        .saturating_add(report.written as u64);
    if report.status == PlaybackStatus::Underrun {
        pcm.stats.underruns = pcm.stats.underruns.saturating_add(1);
    }
    true
}

pub(super) struct NativeTransport {
    // NonNull is !Send/!Sync: keep open, dispatch and destroy on this thread.
    owner: NonNull<c_void>,
    pcm: NonNull<Pcm>,
}

impl NativeTransport {
    pub(super) fn open(
        remote: &CStr,
        application: &CStr,
        capture_name: &CStr,
        playback_name: &CStr,
        source_serial: &CStr,
        labels: Labels<'_>,
        quantum: usize,
    ) -> io::Result<Self> {
        let pcm = NonNull::from(Box::leak(Box::new(Pcm::new(quantum)?)));
        let mut error = 0;
        // SAFETY: strings are live and NUL-terminated (properties copy them);
        // C copies the function table and does not outlive the boxed state.
        let owner = unsafe {
            furami_native_open(
                remote.as_ptr(),
                application.as_ptr(),
                capture_name.as_ptr(),
                playback_name.as_ptr(),
                source_serial.as_ptr(),
                &Properties {
                    capture_media: labels.capture_media.as_ptr(),
                    playback_media: labels.playback_media.as_ptr(),
                    parking: labels.parking.as_ptr(),
                    rate: labels.rate.as_ptr(),
                    fixed_playback: cfg!(audible_owner),
                },
                &Callbacks { capture, playback },
                pcm.cast().as_ptr(),
                &mut error,
            )
        };
        match NonNull::new(owner) {
            Some(owner) => Ok(Self { owner, pcm }),
            None => {
                // SAFETY: C finished all partial cleanup and owns no callbacks.
                drop(unsafe { Box::from_raw(pcm.as_ptr()) });
                Err(io::Error::from_raw_os_error(-error))
            }
        }
    }

    pub(super) fn dispatch(&mut self) -> io::Result<()> {
        // SAFETY: owner is live, main-loop dispatch is exclusive, and there is
        // no access to the Rust PCM or stats while callbacks can use them.
        let status = unsafe { furami_native_dispatch(self.owner.as_ptr(), 25) };
        // SAFETY: dispatch has returned; callbacks cannot access the PCM now.
        let pcm = unsafe { self.pcm.as_ref() };
        if status >= 0 {
            Ok(())
        } else if pcm.stats.capture_max.max(pcm.stats.playback_max) > pcm.quantum {
            Err(io::Error::other("callback exceeds admitted quantum"))
        } else {
            Err(io::Error::from_raw_os_error(-status))
        }
    }

    #[cfg(audible_owner)]
    pub(super) fn arm_fixed(&mut self) -> io::Result<()> {
        // SAFETY: exclusive live owner, outside dispatch. C suppresses both
        // callbacks until the graph and permission fence has completed.
        let result = unsafe { furami_native_arm(self.owner.as_ptr()) };
        if result < 0 {
            return Err(io::Error::from_raw_os_error(-result));
        }
        unsafe { self.pcm.as_mut() }.admitted = true;
        Ok(())
    }

    #[cfg(not(any(silent_owner, audible_owner)))]
    pub(super) fn admit(&mut self) {
        // SAFETY: the owner thread is outside dispatch; no callback is running.
        unsafe { self.pcm.as_mut() }.admitted = true;
    }

    pub(super) fn stats(&self) -> &Stats {
        // SAFETY: this borrow prevents mutable dispatch and drop until it ends.
        &unsafe { self.pcm.as_ref() }.stats
    }
}

impl Drop for NativeTransport {
    fn drop(&mut self) {
        // SAFETY: called once on the same thread, outside dispatch. C removes
        // callbacks and destroys the streams before the Box is dropped.
        unsafe {
            furami_native_close(self.owner.as_ptr());
            drop(Box::from_raw(self.pcm.as_ptr()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parked_callbacks_discard_capture_and_zero_playback() {
        let mut pcm = Pcm::new(32).unwrap();
        let state = (&raw mut pcm).cast();
        let input = [[0.5; 2]; 32];
        let mut output = [[-1.0; 2]; 32];
        // SAFETY: valid spans lent serially for each callback.
        unsafe {
            for _ in 0..4 {
                assert!(capture(state, input.as_ptr(), input.len()));
            }
            assert!(playback(state, output.as_mut_ptr(), output.len()));
        }
        assert_eq!(output, [[0.0; 2]; 32]);
        assert_eq!(pcm.stats.frames_played, 0);

        // Permission must not replay samples captured while parked.
        pcm.admitted = true;
        output.fill([-1.0; 2]);
        // SAFETY: same exclusive span and live state as above.
        unsafe {
            assert!(playback(state, output.as_mut_ptr(), output.len()));
        }
        assert_eq!(output, [[0.0; 2]; 32]);
        assert_eq!(pcm.stats.frames_played, 0);
    }

    #[test]
    fn native_callbacks_cross_the_pcm_bridge() {
        let mut pcm = Pcm::new(32).unwrap();
        pcm.admitted = true;
        let state = (&raw mut pcm).cast();
        let input = [[0.5, -0.25]; 32];
        let mut output = [[-1.0; 2]; 32];
        // SAFETY: all spans are aligned, initialized, and exclusively lent
        // while the same live state is used serially.
        unsafe {
            for _ in 0..3 {
                assert!(capture(state, input.as_ptr(), input.len()));
            }
            assert!(playback(state, output.as_mut_ptr(), output.len()));
        }
        assert_eq!(output, input);
        assert_eq!(pcm.stats.frames_played, 32);
    }

    #[test]
    fn empty_capture_advances_the_ring_between_nonzero_blocks() {
        let mut pcm = Pcm::new(32).unwrap();
        pcm.admitted = true;
        let state = (&raw mut pcm).cast();
        let before = [[0.5, -0.25]; 32];
        let after = [[-0.5, 0.25]; 32];
        let mut output = [[-1.0; 2]; 32];
        // SAFETY: all non-null spans are aligned and exclusively lent, and
        // null represents valid silent capture without a mapped payload.
        unsafe {
            assert!(capture(state, before.as_ptr(), before.len()));
            assert!(!capture(state, std::ptr::null(), 33));
            assert!(capture(state, std::ptr::null(), 32));
            assert!(capture(state, after.as_ptr(), after.len()));
            assert!(capture(state, after.as_ptr(), after.len()));

            assert!(playback(state, output.as_mut_ptr(), output.len()));
            assert_eq!(output[1..31], before[1..31]);
            assert!(playback(state, output.as_mut_ptr(), output.len()));
            // The ring interpolates near block boundaries; check the interior.
            assert_eq!(output[1..31], [[0.0; 2]; 30]);
            assert!(playback(state, output.as_mut_ptr(), output.len()));
            assert_eq!(output[1..31], after[1..31]);
        }
        assert_eq!(pcm.stats.capture_max, 33);
        assert_eq!(pcm.stats.frames_played, 96);
        assert_eq!(pcm.stats.underruns, 0);
    }

    #[test]
    fn native_callbacks_reject_over_budget_without_touching_pcm() {
        let mut pcm = Pcm::new(32).unwrap();
        let state = (&raw mut pcm).cast();
        let input = [[0.5; 2]; 33];
        let mut output = [[-1.0; 2]; 33];
        // SAFETY: all spans are valid; the callbacks should not access them.
        unsafe {
            assert!(!capture(state, input.as_ptr(), input.len()));
            assert!(!playback(state, output.as_mut_ptr(), output.len()));
        }
        assert_eq!(output, [[-1.0; 2]; 33]);
        assert_eq!(pcm.stats.capture_max, 33);
        assert_eq!(pcm.stats.playback_max, 33);
        assert_eq!(pcm.stats.frames_played, 0);
    }
}
