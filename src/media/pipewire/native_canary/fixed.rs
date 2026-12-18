//! Fixed-route policy: one immutable pair per child. A new revision gets
//! a fresh pipe, stream receipts and ring, never a Pulse move.
use super::*;
use std::{io::Write, path::PathBuf};

pub(super) struct Helper {
    path: PathBuf,
    check: &'static str,
    ready: u8,
    run: &'static str,
}

impl Helper {
    pub(super) fn sibling() -> Result<Self, AudioError> {
        // Trust the local build directory, not PATH, cwd, or a helper override.
        let unavailable = |err| AudioError::Unavailable(format!("native sibling: {err}"));
        let path = std::env::current_exe()
            .map_err(unavailable)?
            .with_file_name("furami-pw-native");
        if !path.symlink_metadata().map_err(unavailable)?.is_file() {
            return Err(AudioError::Unavailable(
                "expected a regular native sibling".into(),
            ));
        }
        Ok(Self {
            path,
            check: dev::CHECK,
            ready: dev::READY,
            run: dev::RUN,
        })
    }

    #[cfg(test)]
    pub(super) fn private() -> Self {
        use native_canary::sandbox;
        assert!(sandbox::private());
        Self {
            path: "/canary/audible-helper".into(),
            check: sandbox::PROBE,
            ready: sandbox::VERSION,
            run: "--fixed-v1",
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.path);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for key in REMOVED_ENV {
            command.env_remove(key);
        }
        // Private protocol gate for the child, never a user backend override.
        if self.check == dev::CHECK {
            command.env(dev::OPT_IN, "1");
        }
        command
    }
}

pub(super) fn probe(request: &mut Command, shared: &Shared, ready: u8) -> Result<(), AudioError> {
    let mut probe = OwnedChild::spawn(request, shared, HelperKind::Native)?;
    let limit = Instant::now() + Duration::from_secs(1);
    let supported = loop {
        if shared.cancelled() || Instant::now() >= limit {
            break false;
        }
        match probe.child.try_wait() {
            Ok(Some(status)) => {
                probe.reaped = true;
                break status.code() == Some(i32::from(ready));
            }
            Ok(None) => thread::sleep(POLL),
            Err(_) => break false,
        }
    };
    probe.retire(shared)?;
    if !supported || shared.cancelled() {
        return Err(AudioError::Unavailable("native probe refused".into()));
    }
    Ok(())
}

pub(super) fn fixed_owner(
    open: &LoopbackOpen,
    names: &Names,
    shared: &Shared,
    source: &NativeSourceSnapshot,
    mut pulse: LoopbackPulse,
    helper: Helper,
) -> Result<(), AudioError> {
    probe(helper.command().arg(helper.check), shared, helper.ready)?;
    while !shared.cancelled() {
        let desired = shared.desired.lock().clone();
        pulse.deadline(Instant::now() + OPERATION_TIMEOUT);
        same_source(source, &pulse.source(&open.source)?)?;
        let OutputPlan::Target { target, revision } = &desired.output else {
            // Keep the source subscription live across temporary output loss.
            // Revalidate on notifications, not on every poll.
            pulse.clear_deadline();
            while shared.current(&desired) {
                pulse.drain()?;
                if pulse.source_removed() || pulse.take_dirty() {
                    break;
                }
                thread::sleep(POLL);
            }
            continue;
        };
        if !fresh_target(&mut pulse, target)? {
            return Err(AudioError::Control("fixed destination missing".into()));
        }
        if !shared.current(&desired) {
            continue;
        }
        let mut child = OwnedChild::spawn(
            helper
                .command()
                .arg(helper.run)
                .arg(source.serial.to_string())
                .arg(target.object_serial.to_string())
                .arg(source.rate.to_string())
                .arg(&names.app)
                .stdin(Stdio::piped()),
            shared,
            HelperKind::Native,
        )?;
        tracing::info!(
            event_code = "audio_helper",
            code = "NativeLaunch",
            stage = "NativeStartup",
            revision = revision.get()
        );
        #[cfg(test)]
        println!("spawn revision={} pid={}", revision.get(), child.pid());
        let result = supervise(
            open,
            names,
            shared,
            source,
            &mut pulse,
            &mut child,
            &desired.output,
        )
        .map_err(|error| classify_recording_loss(error, shared, &mut pulse, &open.source, source));
        child.retire(shared)?;
        tracing::info!(
            event_code = "audio_helper",
            code = "NativeLaunch",
            kind = "NativeReleased",
            revision = revision.get()
        );
        #[cfg(test)]
        assert!(
            child.reaped
                && !Path::new(&format!("/proc/{}", child.pid()))
                    .try_exists()
                    .unwrap()
        );
        #[cfg(test)]
        println!("reaped pid={}", child.pid());
        let streams = result?;
        if shared.cancelled() {
            break;
        }
        // Only a previously admitted pair can attest to this withdrawal.
        // Its PID and streams are historical: silence is proven by reaping.
        if let Some((capture, playback)) = &streams {
            let current = shared.desired.lock();
            if let OutputPlan::Silent { reason, .. } = &current.output
                && !shared.cancelled()
            {
                shared.publish(LoopbackEvent::Silent {
                    reason: reason.clone(),
                    receipt: receipt(
                        open,
                        source,
                        &child,
                        (capture, playback),
                        None,
                        &current,
                        true,
                    ),
                });
            }
        }
        // REMOVE notifications are sticky for the lifetime of a subscription.
        drop(pulse);
        pulse = LoopbackPulse::connect(shared.stop.clone(), shared.owner_cancel.clone())?;
    }
    Ok(())
}

fn supervise(
    open: &LoopbackOpen,
    names: &Names,
    shared: &Shared,
    source: &NativeSourceSnapshot,
    pulse: &mut LoopbackPulse,
    child: &mut OwnedChild,
    plan: &OutputPlan,
) -> Result<Option<(OwnedStreamReceipt, OwnedStreamReceipt)>, AudioError> {
    let OutputPlan::Target { target, revision } = plan else {
        unreachable!()
    };
    child
        .child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"O")
        .map_err(|e| AudioError::Control(format!("fixed open: {e}")))?;
    let deadline = Instant::now() + OPERATION_TIMEOUT;
    let (capture, playback) = loop {
        if Instant::now() >= deadline {
            return Err(AudioError::Unavailable("native streams timed out".into()));
        }
        if shared.cancelled() || shared.desired.lock().output != *plan {
            return Ok(None);
        }
        child.alive()?;
        let capture = attributed(pulse.streams(true, None)?, names, true, child.pid())?;
        let playback = attributed(pulse.streams(false, None)?, names, false, child.pid())?;
        if let (Some(c), Some(p)) = (capture, playback) {
            if c.target == source.pulse_index && p.target == target.pulse_index {
                break (stream_receipt(&c), stream_receipt(&p));
            }
            if (c.target != INVALID_INDEX && c.target != source.pulse_index)
                || (p.target != INVALID_INDEX && p.target != target.pulse_index)
            {
                return Err(AudioError::Control("unexpected fixed peer".into()));
            }
        }
        thread::sleep(POLL);
    };
    pulse.bind_streams(capture.index, playback.index);
    let mut applied = None;
    while !shared.cancelled() {
        pulse.drain()?;
        child.alive()?;
        let desired = shared.desired.lock().clone();
        if desired.output != *plan {
            break;
        }
        let changed = applied != Some(desired.serial);
        if !pulse.take_dirty() && !changed {
            thread::sleep(POLL);
            continue;
        }
        pulse.deadline(Instant::now() + OPERATION_TIMEOUT);
        if changed {
            confirm_mute(pulse, names, child, &playback, true)?;
            confirm_gain(pulse, names, child, &playback, desired.gain)?;
            check_capture(pulse, names, child, source, &capture)?;
            if !fresh_target(pulse, target)?
                || fresh_stream(pulse, names, child, false, &playback)?.target != target.pulse_index
            {
                return Err(AudioError::Control("fixed route lost".into()));
            }
            if confirm_admitted_mute(
                pulse,
                names,
                child,
                &playback,
                desired.gain.muted,
                shared,
                &desired,
            )?
            .is_none()
            {
                continue;
            }
            #[cfg(test)]
            if applied.is_none() && native_canary::sandbox::private() {
                // Hold PCM back even with Pulse unmuted. The private supervisor
                // checks both links and records the actual outputs here.
                native_canary::wait_checkpoint(&format!("before-{}", revision.get()), || {
                    !shared.current(&desired)
                });
                if !shared.current(&desired) {
                    continue;
                }
                pulse.deadline(Instant::now() + OPERATION_TIMEOUT);
            }
        }
        check_capture(pulse, names, child, source, &capture)?;
        let row = fresh_stream(pulse, names, child, false, &playback)?;
        let volume = native_volume(desired.gain);
        if row.target != target.pulse_index
            || !fresh_target(pulse, target)?
            || pulse.sink_removed(target.pulse_index)
            || row.muted != desired.gain.muted
            || row.volumes.len() != 2
            || row.volumes.iter().any(|v| v.abs_diff(volume) > 1)
        {
            return Err(AudioError::Control("fixed playback diverged".into()));
        }
        pulse.check_lifetime()?;
        child.alive()?;
        if changed && let Some(_current) = shared.admission(&desired) {
            if applied.is_none() {
                child
                    .child
                    .stdin
                    .as_mut()
                    .unwrap()
                    .write_all(b"A")
                    .map_err(|e| AudioError::Control(format!("fixed permit: {e}")))?;
                tracing::info!(
                    event_code = "audio_helper",
                    code = "NativeLaunch",
                    kind = "OpenVerified",
                    revision = revision.get(),
                    success = true
                );
                #[cfg(test)]
                println!("admitted pid={}", child.pid());
            }
            shared.publish(LoopbackEvent::Active(receipt(
                open,
                source,
                child,
                (&capture, &playback),
                Some(target.clone()),
                &desired,
                desired.gain.muted,
            )));
            applied = Some(desired.serial);
        }
        pulse.clear_deadline();
    }
    Ok(applied.map(|_| (capture, playback)))
}
