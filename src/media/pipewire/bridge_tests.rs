use super::*;

const SILENCE: Frame = [0.0, 0.0];

fn ramp(i: usize) -> Frame {
    [i as f32, -(i as f32)]
}

#[test]
fn rejects_invalid_callback_configuration() {
    assert!(stereo_bridge(0, 1).is_none());
    assert!(stereo_bridge(4, 0).is_none());
    assert!(stereo_bridge(4, 5).is_none());
    assert!(stereo_bridge(usize::MAX, 4).is_none());
    assert!(stereo_bridge(MAX_BLOCK_FRAMES, MAX_BLOCK_FRAMES).is_some());
}

#[test]
fn primes_with_silence_then_delivers_ordered_whole_stereo_frames() {
    let (mut capture, mut playback) = stereo_bridge(4, 4).unwrap();
    let mut out = [[99.0; 2]; 4];

    assert_eq!(
        capture.push(&[ramp(0), ramp(1), ramp(2), ramp(3)]),
        CaptureStatus::Queued
    );
    assert_eq!(playback.render(&mut out).status, PlaybackStatus::Priming);
    assert_eq!(out, [SILENCE; 4]);

    assert_eq!(
        capture.push(&[ramp(4), ramp(5), ramp(6), ramp(7)]),
        CaptureStatus::Queued
    );
    assert_eq!(capture.push(&[ramp(8)]), CaptureStatus::Queued);
    let report = playback.render(&mut out);
    assert_eq!(report.status, PlaybackStatus::Playing);
    assert_eq!((report.written, report.discarded), (4, 0));
    assert_eq!(out, [ramp(0), ramp(1), ramp(2), ramp(3)]);
}

#[test]
fn rejects_oversized_blocks_and_treats_empty_callbacks_as_no_ops() {
    // Staying below the safety ceiling does not make an out-of-contract block legal.
    let (mut capture, mut playback) = stereo_bridge(8192, 4).unwrap();
    let mut oversized = [[99.0; 2]; 5];
    assert_eq!(capture.push(&oversized), CaptureStatus::Oversized);
    assert_eq!(
        playback.render(&mut oversized).status,
        PlaybackStatus::Oversized
    );
    assert_eq!(oversized, [SILENCE; 5]);
    assert_eq!(capture.push(&[]), CaptureStatus::Queued);
    assert_eq!(playback.render(&mut []).status, PlaybackStatus::Priming);

    let mut short = [[99.0; 2]; 1];
    assert_eq!(playback.render(&mut short).status, PlaybackStatus::Priming);
    assert_eq!(short, [SILENCE; 1]);
}

#[test]
fn starvation_zero_fills_and_reprimes_without_leaking_old_frames() {
    let (mut capture, mut playback) = stereo_bridge(4, 4).unwrap();
    let old = [0.75, -0.5];
    let mut out = [SILENCE; 4];

    for n in [4, 4, 2] {
        assert_eq!(capture.push(&[old; 4][..n]), CaptureStatus::Queued);
    }
    assert_eq!(playback.render(&mut out).status, PlaybackStatus::Playing);
    assert_eq!(playback.render(&mut []).status, PlaybackStatus::Playing);
    assert_eq!(playback.render(&mut out).status, PlaybackStatus::Playing);

    let report = playback.render(&mut out);
    assert_eq!(report.status, PlaybackStatus::Underrun);
    assert!((1..4).contains(&report.written));
    assert!(out[..report.written].iter().all(|frame| *frame == old));
    assert!(out[report.written..].iter().all(|frame| *frame == SILENCE));

    for start in [0, 4] {
        let fresh: [Frame; 4] = std::array::from_fn(|i| ramp(100 + start + i));
        assert_eq!(capture.push(&fresh), CaptureStatus::Queued);
        assert_eq!(playback.render(&mut out).status, PlaybackStatus::Priming);
        assert_eq!(out, [SILENCE; 4]);
    }
    assert_eq!(capture.push(&[ramp(108)]), CaptureStatus::Queued);
    let report = playback.render(&mut out);
    assert_eq!(report.status, PlaybackStatus::Playing);
    assert_eq!((report.written, report.discarded), (4, 0));
    // The restart uses neither the old samples nor their interpolation phase.
    assert_eq!(out, std::array::from_fn(|i| ramp(100 + i)));
}

#[test]
fn preserves_order_when_starting_with_a_large_backlog() {
    let (mut capture, mut playback) = stereo_bridge(4, 4).unwrap();
    for start in [0, 4, 8, 12] {
        assert_eq!(
            capture.push(&std::array::from_fn::<_, 4, _>(|i| ramp(start + i))),
            CaptureStatus::Queued
        );
    }
    let mut out = [SILENCE; 4];
    let report = playback.render(&mut out);
    assert_eq!(report.status, PlaybackStatus::Playing);
    assert_eq!((report.written, report.discarded), (4, 0));
    assert_eq!(out, std::array::from_fn(ramp));
}

#[test]
fn preserves_order_when_backlog_reaches_capacity_without_overflow() {
    const Q: usize = 8;
    let (mut capture, mut playback) = stereo_bridge(Q, Q).unwrap();
    let mut out = [SILENCE; Q];
    assert_eq!(capture.shared.capacity, 4 * Q + 2);

    for start in [0, Q, 2 * Q] {
        let input: [Frame; Q] = std::array::from_fn(|i| ramp(start + i));
        assert_eq!(capture.push(&input), CaptureStatus::Queued);
    }
    assert_eq!(playback.render(&mut out).status, PlaybackStatus::Playing);

    for start in [3 * Q, 4 * Q] {
        let input: [Frame; Q] = std::array::from_fn(|i| ramp(start + i));
        assert_eq!(capture.push(&input), CaptureStatus::Queued);
    }
    assert_eq!(
        capture.push(&[ramp(5 * Q), ramp(5 * Q + 1)]),
        CaptureStatus::Queued
    );

    let report = playback.render(&mut out);
    assert_eq!(report.status, PlaybackStatus::Playing);
    assert_eq!((report.written, report.discarded), (Q, 0));
    assert_eq!(out[0], ramp(Q));
    for (i, frame) in out.iter().enumerate() {
        let expected = (Q + i) as f32;
        assert!((frame[0] - expected).abs() <= MAX_CORRECTION as f32 * i as f32 + 1e-6);
        assert_eq!(frame[0], -frame[1]);
    }
}

#[test]
fn overflow_is_bounded_and_requires_a_clean_prefill_after_acknowledgement() {
    let (mut capture, mut playback) = stereo_bridge(4, 4).unwrap();
    let old = [0.75, 0.5];
    let new = [-0.5, -0.25];
    let mut out = [[99.0; 2]; 4];

    for n in [4, 4, 4, 4, 2] {
        assert_eq!(capture.push(&[old; 4][..n]), CaptureStatus::Queued);
    }
    assert_eq!(capture.push(&[new]), CaptureStatus::Overrun);
    assert_eq!(capture.push(&[new; 4]), CaptureStatus::Overrun);
    let report = playback.render(&mut out);
    assert_eq!(report.status, PlaybackStatus::Overrun);
    assert_eq!((report.written, report.discarded), (0, 18));
    assert_eq!(out, [SILENCE; 4]);
    assert_eq!(playback.render(&mut out).status, PlaybackStatus::Priming);

    for n in [3, 4, 2] {
        assert_eq!(capture.push(&[new; 4][..n]), CaptureStatus::Queued);
    }
    assert_eq!(playback.render(&mut out).status, PlaybackStatus::Playing);
    assert_eq!(out, [new; 4]);
}

#[test]
fn concurrent_overflow_recovers_without_replaying_old_ring_slots() {
    use std::{sync::Barrier, thread};

    const Q: usize = 8;
    const OLD: Frame = [0.75, -0.5];
    let (mut capture, mut playback) = stereo_bridge(Q, Q).unwrap();
    let mut out = [SILENCE; Q];
    for _ in 0..3 {
        assert_eq!(capture.push(&[OLD; Q]), CaptureStatus::Queued);
    }
    // Touch every physical slot with old data and advance the resampler phase.
    for _ in 0..capture.shared.frames.len() / Q {
        assert_eq!(playback.render(&mut out).status, PlaybackStatus::Playing);
        assert_eq!(capture.push(&[OLD; Q]), CaptureStatus::Queued);
    }
    assert!(playback.fraction > 0.0);

    for size in [Q, 2] {
        assert_eq!(capture.push(&[OLD; Q][..size]), CaptureStatus::Queued);
    }
    let barrier = Barrier::new(2);
    let first_render = thread::scope(|scope| {
        let producer = scope.spawn(|| {
            barrier.wait();
            // The ring starts full. If playback advances its read cursor first,
            // keep filling, so this run still publishes an overflow.
            (0..5).any(|_| capture.push(&[OLD; Q]) == CaptureStatus::Overrun)
        });
        barrier.wait();
        let report = playback.render(&mut out);
        assert!(producer.join().expect("capture callback panicked"));
        report
    });

    let acknowledgement = if first_render.status == PlaybackStatus::Overrun {
        assert_eq!(first_render.discarded, 4 * Q + 2);
        first_render
    } else {
        // A render that misses the flag may finish from its old snapshot,
        // but the following render must purge the remainder before restarting.
        assert_eq!(first_render.status, PlaybackStatus::Playing);
        assert_eq!(out, [OLD; Q]);
        let remaining = capture.write.wrapping_sub(playback.read);
        let report = playback.render(&mut out);
        assert_eq!(report.discarded, remaining);
        report
    };
    assert_eq!(acknowledgement.status, PlaybackStatus::Overrun);
    assert_eq!(acknowledgement.written, 0);
    assert_eq!(out, [SILENCE; Q]);

    // All fresh input reuses slots that still hold samples from before overflow.
    for start in [0, Q] {
        let input: [Frame; Q] = std::array::from_fn(|i| ramp(100 + start + i));
        assert_eq!(capture.push(&input), CaptureStatus::Queued);
        assert_eq!(playback.render(&mut out).status, PlaybackStatus::Priming);
        assert_eq!(out, [SILENCE; Q]);
    }
    assert_eq!(capture.push(&[ramp(100 + 2 * Q)]), CaptureStatus::Queued);
    let report = playback.render(&mut out);
    assert_eq!(report.status, PlaybackStatus::Playing);
    assert_eq!((report.written, report.discarded), (Q, 0));
    assert_eq!(out, std::array::from_fn(|i| ramp(100 + i)));
}

#[test]
fn cursors_cross_usize_wrap_without_replaying_or_corrupting_data() {
    let (mut capture, mut playback) = stereo_bridge(4, 4).unwrap();
    let start = usize::MAX - 2;
    capture.write = start;
    playback.read = start;
    capture.shared.read.0.store(start, Ordering::Relaxed);
    capture.shared.write.0.store(start, Ordering::Relaxed);

    for block in [
        &[ramp(1), ramp(2), ramp(3), ramp(4)][..],
        &[ramp(5), ramp(6), ramp(7), ramp(8)],
        &[ramp(9)],
    ] {
        assert_eq!(capture.push(block), CaptureStatus::Queued);
    }
    let mut out = [SILENCE; 4];
    assert_eq!(playback.render(&mut out).status, PlaybackStatus::Playing);
    assert_eq!(out, [ramp(1), ramp(2), ramp(3), ramp(4)]);
    assert_eq!(playback.render(&mut out).status, PlaybackStatus::Playing);
    assert!(out.windows(2).all(|pair| pair[0][0] < pair[1][0]));
    assert!(out.iter().all(|frame| frame[0] == -frame[1]));
}

#[test]
fn transfers_coherent_frames_between_concurrent_callbacks() {
    use std::{sync::mpsc::sync_channel, thread};

    const BLOCK: usize = 64;
    let (mut capture, mut playback) = stereo_bridge(BLOCK, BLOCK).unwrap();
    for start in [0, BLOCK, 2 * BLOCK] {
        let input: [Frame; BLOCK] = std::array::from_fn(|i| ramp(start + i));
        assert_eq!(capture.push(&input), CaptureStatus::Queued);
    }

    thread::scope(|scope| {
        let (captured, receive_capture) = sync_channel(0);
        let (played, receive_playback) = sync_channel(0);
        scope.spawn(move || {
            for round in 3..515 {
                let input: [Frame; BLOCK] = std::array::from_fn(|i| ramp(round * BLOCK + i));
                assert_eq!(capture.push(&input), CaptureStatus::Queued);
                captured.send(()).expect("playback callback still active");
                receive_playback
                    .recv()
                    .expect("playback callback completed");
            }
        });

        let mut last = -1.0;
        let mut output = [SILENCE; BLOCK];
        for _ in 3..515 {
            // Run the two callbacks in either order. The handshake bounds the
            // scheduling gap without serializing access to individual frames.
            let report = playback.render(&mut output);
            assert_eq!(report.status, PlaybackStatus::Playing);
            assert_eq!(report.written, BLOCK);
            for [left, right] in output {
                assert!(left > last);
                assert_eq!(left, -right);
                last = left;
            }
            receive_capture.recv().expect("capture callback completed");
            played.send(()).expect("capture callback still active");
        }
    });
}

#[test]
fn single_frame_blocks_keep_at_least_one_frame_of_drift_headroom() {
    for ppm in [-1_200, 1_200] {
        assert_clock_case(&[1], &[1], 0, ppm);
    }
}

// Compare simulated callback timestamps exactly; no sleeps or host audio.
fn simulate_clocks(
    (mut capture, mut playback): (CaptureEnd, PlaybackEnd),
    capture_pattern: &[usize],
    playback_pattern: &[usize],
    phase: usize,
    ppm: i64,
    duration: usize,
) -> (usize, usize, f64) {
    let mut input = vec![SILENCE; *capture_pattern.iter().max().unwrap()];
    let mut output = vec![SILENCE; *playback_pattern.iter().max().unwrap()];
    let (mut captured, mut requested) = (0, 0);
    let mut capture_sizes = capture_pattern.iter().copied().cycle();
    let mut playback_sizes = playback_pattern.iter().copied().cycle();
    let mut first_playback = None;
    let mut max_backlog = 0;
    let mut last_sample = None;
    let mut baseline = None;
    let mut measured_ppm = 0.0;

    while requested < duration {
        let now = requested + phase;
        let case = (capture_pattern, playback_pattern, phase, ppm, now);
        if captured as i64 * 1_000_000 <= now as i64 * (1_000_000 + ppm) {
            let size = capture_sizes.next().unwrap();
            for (i, frame) in input[..size].iter_mut().enumerate() {
                *frame = ramp(1 + captured + i);
            }
            assert_eq!(
                capture.push(&input[..size]),
                CaptureStatus::Queued,
                "{case:?}"
            );
            captured += size;
        } else {
            let size = playback_sizes.next().unwrap();
            let backlog = captured.wrapping_sub(playback.read);
            let report = playback.render(&mut output[..size]);
            assert_eq!(report.discarded, 0, "{case:?}: {report:?}");
            if first_playback.is_none() && report.status == PlaybackStatus::Priming {
                assert_eq!(report.written, 0, "{case:?}");
                assert!(
                    output[..size].iter().all(|&frame| frame == SILENCE),
                    "{case:?}"
                );
            } else {
                assert_eq!(report.status, PlaybackStatus::Playing, "{case:?}");
                assert_eq!(report.written, size, "{case:?}");
                first_playback.get_or_insert(now);
                max_backlog = max_backlog.max(backlog);
                for &[left, right] in &output[..size] {
                    assert_eq!(left, -right, "{case:?}");
                    if let Some(last) = last_sample {
                        // Allow f32 rounding of the ramp plus the bounded rate
                        // correction, not a held sample, a jump or silence.
                        assert!(
                            (0.75..=1.25).contains(&(left - last)),
                            "{case:?}: {last} -> {left}"
                        );
                    } else {
                        assert_eq!(left, 1.0, "{case:?}");
                    }
                    last_sample = Some(left);
                }

                if now >= 48_000 * 8 {
                    let (at, source) = *baseline.get_or_insert((now, output[0][0]));
                    if now > at {
                        measured_ppm =
                            ((f64::from(output[0][0] - source) / (now - at) as f64) - 1.0) * 1e6;
                    }
                }
            }
            requested += size;
        }
    }

    (
        first_playback.expect("never primed"),
        max_backlog,
        measured_ppm,
    )
}

#[test]
fn nearly_one_block_of_playback_phase_does_not_drop_pcm_during_convergence() {
    const Q: usize = 512;
    simulate_clocks(stereo_bridge(Q, Q).unwrap(), &[Q], &[Q], Q - 1, 100, 48_000);
}

#[test]
fn safety_ceiling_does_not_set_prefill_or_backlog() {
    const Q: usize = 128;
    let (prefill, backlog, _) = simulate_clocks(
        stereo_bridge(8192, Q).unwrap(),
        &[Q],
        &[Q],
        0,
        0,
        48_000 * 4,
    );
    assert!(
        prefill <= 2 * Q && backlog <= 3 * Q + 2,
        "Q={Q}, ceiling=8192: prefill {prefill}, peak backlog {backlog} frames"
    );
}

fn assert_clock_case(capture: &[usize], playback: &[usize], phase: usize, ppm: i64) -> f64 {
    let quantum = *capture.iter().chain(playback).max().unwrap();
    let (prefill, backlog, measured_ppm) = simulate_clocks(
        stereo_bridge(MAX_BLOCK_FRAMES, quantum).unwrap(),
        capture,
        playback,
        phase,
        ppm,
        48_000 * 38,
    );
    let case = (capture, playback, phase, ppm);
    assert!(prefill <= 3 * quantum + 2, "{case:?}: prefill {prefill}");
    assert!(backlog <= 4 * quantum + 2, "{case:?}: backlog {backlog}");
    measured_ppm
}

#[test]
fn fixed_quanta_absorb_both_clock_directions_across_callback_phases() {
    for (quantum, drift) in [(32, 100), (128, 1_200), (512, 1_200)] {
        for phase in [0, quantum / 2, quantum - 1] {
            for ppm in [-drift, drift] {
                // When equal-sized callbacks cross, the fill can jump by a
                // quantum, biasing a finite-window rate measurement.
                assert_clock_case(&[quantum], &[quantum], phase, ppm);
            }
        }
    }
}

#[test]
fn different_and_varying_quanta_absorb_drift_across_callback_phases() {
    for (capture, playback) in [
        (&[512, 400, 512][..], &[441, 480][..]),
        (&[512], &[64]),
        (&[64], &[512]),
        (&[512, 11], &[257, 512, 32]),
    ] {
        let quantum = *playback.iter().max().unwrap();
        for phase in [0, quantum / 2, quantum - 1] {
            for ppm in [-1_200, 1_200] {
                let measured_ppm = assert_clock_case(capture, playback, phase, ppm);
                assert!(
                    (measured_ppm - ppm as f64).abs() < 70.0,
                    "{capture:?} / {playback:?}, phase {phase}, {ppm} ppm: measured {measured_ppm} ppm"
                );
            }
        }
    }
}
