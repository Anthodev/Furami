//! Test-binary-only adapters for the private graph.
#[derive(Clone, Copy)]
pub(super) enum Mode {
    Silent,
    Fixed,
}
use super::*;
use crate::domain::capture::{ObservationEpoch, WatchId};

pub(super) mod sandbox;
const HELPER_PATH: &str = "/canary/silent-helper";

fn command(path: &str) -> Command {
    let mut command = Command::new(path);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

pub(super) fn spawn(
    names: &Names,
    source: &NativeSourceSnapshot,
    shared: &Shared,
) -> Result<OwnedChild, AudioError> {
    if !sandbox::private() {
        return Err(AudioError::Unavailable("private sandbox required".into()));
    }
    probe(command(HELPER_PATH).arg(sandbox::PROBE), shared)?;
    OwnedChild::spawn(
        command(HELPER_PATH)
            .arg("--silent-v1")
            .arg(source.serial.to_string())
            .arg(source.rate.to_string())
            .arg(&names.app)
            .stdin(Stdio::piped()),
        shared,
        HelperKind::Native,
    )
}

fn probe(request: &mut Command, shared: &Shared) -> Result<(), AudioError> {
    fixed::probe(request, shared, sandbox::VERSION)
}

#[test]
fn rejects_missing_incompatible_and_stalled_probes() {
    let owner = super::tests::mailbox_owner();
    let shared = &owner.shared;
    assert!(probe(&mut Command::new("/no-such-furami-helper"), shared).is_err());
    assert!(probe(&mut Command::new("/usr/bin/true"), shared).is_err());
    let start = Instant::now();
    assert!(probe(Command::new("/usr/bin/sleep").arg("30"), shared).is_err());
    assert!(start.elapsed() < OPERATION_TIMEOUT);
    assert_eq!(owner.helper_observations(), HelperObservations::default());
}

pub(super) fn close(child: &mut OwnedChild, shared: &Shared) {
    drop(child.child.stdin.take());
    let limit = Instant::now() + Duration::from_millis(500);
    while !child.reaped && Instant::now() < limit && !child.observed_exit(shared, "silent-eof") {
        thread::sleep(POLL);
    }
}

fn fixture(mode: Mode) -> (Seed, Arc<AtomicBool>, LiveSinkTarget) {
    assert!(sandbox::private());
    let cancel = Arc::new(AtomicBool::new(false));
    let mut pulse =
        LoopbackPulse::connect(Arc::new(AtomicBool::new(false)), cancel.clone()).unwrap();
    pulse.deadline(Instant::now() + OPERATION_TIMEOUT);
    let sinks = pulse.sinks().unwrap();
    let target = |name| {
        sinks
            .iter()
            .find(|row| row.target.identity.name() == name)
            .unwrap()
            .target
            .clone()
    };
    let first = target("SIM-sink");
    let second = target(match mode {
        Mode::Silent => "SIM-withdrawn",
        Mode::Fixed => "SIM-B",
    });
    drop(pulse);
    let revision = OutputRevision::first();
    let gain = PlaybackGain::new(60, false).unwrap();
    let sibling = matches!(mode, Mode::Fixed) && Path::new("/canary/dev-owner").exists();
    let seed = Seed {
        backend: if sibling {
            AudioBackend::Native
        } else {
            AudioBackend::Legacy
        },
        native: (!sibling).then_some(mode),
        generation: Generation::new(11).unwrap(),
        epoch: AudioEpoch::new(12).unwrap(),
        attempt: AttemptId::new(13).unwrap(),
        source: AudioSourceIdentity::new("SIM-source".into(), vec![]).unwrap(),
        watch: WatchStamp {
            watch: WatchId::new(1).unwrap(),
            epoch: ObservationEpoch::new(1).unwrap(),
        },
        output: first,
        output_revision: revision,
        gain,
    };
    (seed, cancel, second)
}

#[test]
#[ignore = "only under native_canary.py --owner-test in private bubblewrap"]
fn silent_owner() {
    let (seed, cancel, second) = fixture(Mode::Silent);
    let first = seed.output.clone();
    let gain = seed.gain;
    let revision = seed.output_revision;
    let mut owner = LoopbackOwner::start(seed, cancel.clone()).unwrap();
    let mut next = || {
        let deadline = Instant::now() + OPERATION_TIMEOUT * 2;
        loop {
            assert!(Instant::now() < deadline, "owner event timed out");
            if let Some(event) = owner.poll() {
                match event {
                    LoopbackEvent::Opening
                    | LoopbackEvent::UnlinkedReady(_)
                    | LoopbackEvent::Switching { .. } => (),
                    other => return other,
                }
            }
            thread::sleep(POLL);
        }
    };
    let first_event = next();
    let LoopbackEvent::Active(initial) = first_event else {
        panic!("{first_event:?}")
    };
    assert_eq!(initial.destination(), Some(&first));
    assert_eq!(initial.gain(), gain);
    assert!(!initial.effective_muted());
    println!("silent owner pid={}", initial.child_pid());
    checkpoint("initial");
    let changed = PlaybackGain::new(35, true).unwrap();
    owner.submit(LoopbackCommand::SetGain(changed)).unwrap();
    wait_active(&mut owner, &initial, &first, changed);
    checkpoint("volume");
    owner
        .submit(LoopbackCommand::SetOutput(OutputPlan::Target {
            revision: revision.next(),
            target: second.clone(),
        }))
        .unwrap();
    wait_active(&mut owner, &initial, &second, changed);
    assert!(
        owner
            .submit(LoopbackCommand::SetOutput(OutputPlan::Target {
                revision,
                target: first
            }))
            .is_err()
    );
    // The supervisor withdraws the second sink with the default still present.
    let deadline = Instant::now() + OPERATION_TIMEOUT * 2;
    loop {
        assert!(Instant::now() < deadline, "withdrawal not observed");
        match owner.poll() {
            Some(LoopbackEvent::Silent {
                reason: OutputSilence::NoAvailableOutput,
                receipt,
            }) => {
                assert!(receipt.destination().is_none() && receipt.effective_muted());
                assert_eq!(receipt.output_revision(), revision.next());
                assert_eq!(receipt.playback(), initial.playback());
                break;
            }
            None | Some(LoopbackEvent::Switching { .. }) => (),
            event => panic!("{event:?}"),
        }
        thread::sleep(POLL);
    }
    checkpoint("withdrawn");
    cancel.store(true, Ordering::Release);
    let deadline = Instant::now() + OPERATION_TIMEOUT;
    loop {
        if let Some(outcome) = owner.try_join() {
            outcome.unwrap();
            break;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(POLL);
    }
}

#[test]
#[ignore = "only under native_canary.py --dev-owner in private bubblewrap"]
fn dev_refused() {
    let (seed, cancel, _) = fixture(Mode::Fixed);
    assert!(seed.native.is_none());
    let mut owner = LoopbackOwner::start(seed, cancel).unwrap();
    let deadline = Instant::now() + OPERATION_TIMEOUT;
    loop {
        if let Some(result) = owner.try_join() {
            let Err(AudioError::Unavailable(detail)) = result else {
                panic!("unexpected DEV refusal: {result:?}");
            };
            assert!(
                detail.starts_with("native sibling:") || detail == "native probe refused",
                "{detail}"
            );
            assert_eq!(owner.helper_observations(), HelperObservations::default());
            println!("DEV refused without fallback: {detail}");
            return;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(POLL);
    }
}

fn active(owner: &mut LoopbackOwner) -> LoopbackReceipt {
    let deadline = Instant::now() + OPERATION_TIMEOUT * 2;
    loop {
        assert!(Instant::now() < deadline);
        match owner.poll() {
            Some(LoopbackEvent::Active(row)) => return row,
            None | Some(LoopbackEvent::Opening | LoopbackEvent::Switching { .. }) => {
                thread::sleep(POLL)
            }
            event => panic!("{event:?}"),
        }
    }
}

fn joined(owner: &mut LoopbackOwner, pid: u32) -> Result<(), AudioError> {
    let deadline = Instant::now() + OPERATION_TIMEOUT;
    loop {
        if let Some(result) = owner.try_join() {
            assert!(!Path::new(&format!("/proc/{pid}")).try_exists().unwrap());
            return result;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(POLL);
    }
}

#[test]
#[ignore = "only under native_canary.py --owner-test in private bubblewrap"]
fn audible_owner() {
    let (seed, cancel, second) = fixture(Mode::Fixed);
    let first = seed.output.clone();
    let revision = seed.output_revision;
    let mut owner = LoopbackOwner::start(seed, cancel).unwrap();
    let a = active(&mut owner);
    assert_eq!(a.destination(), Some(&first));
    checkpoint("playing-a");
    for (phase, muted) in [("muted-a", true), ("quiet-a", false)] {
        let gain = PlaybackGain::new(50, muted).unwrap();
        owner.submit(LoopbackCommand::SetGain(gain)).unwrap();
        wait_active(&mut owner, &a, &first, gain);
        checkpoint(phase);
    }
    owner
        .submit(LoopbackCommand::SetOutput(OutputPlan::Target {
            revision: revision.next(),
            target: second.clone(),
        }))
        .unwrap();
    let b = active(&mut owner);
    assert_eq!(b.destination(), Some(&second));
    assert_eq!(b.gain(), PlaybackGain::new(50, false).unwrap());
    assert_eq!(b.output_revision(), revision.next());
    assert_ne!(a.child_pid(), b.child_pid());
    assert_ne!(a.capture().serial, b.capture().serial);
    assert_ne!(a.playback().serial, b.playback().serial);
    checkpoint("playing-b");
    let error = joined(&mut owner, b.child_pid()).unwrap_err();
    assert!(matches!(owner.poll(), Some(LoopbackEvent::Failed(e)) if e == error));
    checkpoint("lost-b");
}

#[test]
#[ignore = "only under native_canary.py --owner-test in private bubblewrap"]
fn audible_cancel() {
    let (seed, cancel, _) = fixture(Mode::Fixed);
    let mut owner = LoopbackOwner::start(seed, cancel.clone()).unwrap();
    let a = active(&mut owner);
    checkpoint("cancel-a");
    cancel.store(true, Ordering::Release);
    joined(&mut owner, a.child_pid()).unwrap();
}

#[test]
#[ignore = "only under native_canary.py --owner-test in private bubblewrap"]
fn audible_external() {
    let (seed, cancel, _) = fixture(Mode::Fixed);
    let mut owner = LoopbackOwner::start(seed, cancel.clone()).unwrap();
    let a = active(&mut owner);
    checkpoint("external");
    // Pulse may still report the original destination despite a second link.
    cancel.store(true, Ordering::Release);
    println!("external outcome: {:?}", joined(&mut owner, a.child_pid()));
}

#[test]
#[ignore = "only under native_canary.py --owner-test in private bubblewrap"]
fn audible_source_loss() {
    let (seed, cancel, _) = fixture(Mode::Fixed);
    let mut owner = LoopbackOwner::start(seed, cancel).unwrap();
    let a = active(&mut owner);
    checkpoint("source-loss");
    let error = joined(&mut owner, a.child_pid()).unwrap_err();
    assert!(
        matches!(
            error,
            AudioError::SourceMissing { .. } | AudioError::SourceChanged { .. }
        ),
        "{error:?}"
    );
    assert!(matches!(owner.poll(), Some(LoopbackEvent::SourceLost(e)) if e == error));
    println!("confirmed source loss: {error:?}");
    checkpoint("source-retired");

    // Model a fresh watch admission, not a restart by the retired worker.
    let (mut returned, cancel, _) = fixture(Mode::Fixed);
    returned.epoch = AudioEpoch::new(a.epoch().get() + 1).unwrap();
    returned.watch.epoch = ObservationEpoch::new(a.watch().epoch.get() + 1).unwrap();
    let mut next = LoopbackOwner::start(returned, cancel).unwrap();
    let b = active(&mut next);
    assert_eq!(a.source(), b.source());
    assert_ne!(a.source_serial(), b.source_serial());
    assert_ne!(a.child_pid(), b.child_pid());
    assert_ne!(a.epoch(), b.epoch());
    checkpoint("source-returned");
    next.stop();
    joined(&mut next, b.child_pid()).unwrap();
}

#[test]
#[ignore = "only under native_canary.py --owner-test in private bubblewrap"]
fn audible_withdraw() {
    let (seed, cancel, second) = fixture(Mode::Fixed);
    let mut owner = LoopbackOwner::start(seed, cancel).unwrap();
    let a = active(&mut owner);
    checkpoint("withdraw-a");
    owner
        .submit(LoopbackCommand::SetOutput(OutputPlan::Silent {
            revision: a.output_revision().next(),
            reason: OutputSilence::NoAvailableOutput,
        }))
        .unwrap();
    let deadline = Instant::now() + OPERATION_TIMEOUT;
    loop {
        assert!(Instant::now() < deadline);
        match owner.poll() {
            Some(LoopbackEvent::Silent {
                reason: OutputSilence::NoAvailableOutput,
                receipt,
            }) => {
                assert_eq!(receipt.output_revision(), a.output_revision().next());
                assert!(receipt.effective_muted());
                assert_eq!(receipt.destination(), None);
                assert!(
                    !Path::new(&format!("/proc/{}", a.child_pid()))
                        .try_exists()
                        .unwrap()
                );
                break;
            }
            None | Some(LoopbackEvent::Switching { .. }) => thread::sleep(POLL),
            event => panic!("{event:?}"),
        }
    }
    let gain = PlaybackGain::new(50, true).unwrap();
    owner.submit(LoopbackCommand::SetGain(gain)).unwrap();
    let revision = a.output_revision().next().next();
    owner
        .submit(LoopbackCommand::SetOutput(OutputPlan::Target {
            revision,
            target: second.clone(),
        }))
        .unwrap();
    let b = active(&mut owner);
    assert_eq!(b.destination(), Some(&second));
    assert_eq!(b.output_revision(), revision);
    assert_eq!(b.gain(), gain);
    assert_ne!(a.child_pid(), b.child_pid());
    assert_ne!(a.capture().serial, b.capture().serial);
    assert_ne!(a.playback().serial, b.playback().serial);
    owner.submit(LoopbackCommand::Retire).unwrap();
    joined(&mut owner, b.child_pid()).unwrap();
}

fn checkpoint(phase: &str) {
    wait_checkpoint(phase, || false);
}

pub(super) fn wait_checkpoint(phase: &str, cancelled: impl Fn() -> bool) {
    println!("checkpoint {phase}");
    let deadline = Instant::now() + OPERATION_TIMEOUT;
    while !cancelled() && !Path::new(&format!("/canary/{phase}.ack")).exists() {
        assert!(Instant::now() < deadline, "missing supervisor ack {phase}");
        thread::sleep(POLL);
    }
}

fn wait_active(
    owner: &mut LoopbackOwner,
    initial: &LoopbackReceipt,
    target: &LiveSinkTarget,
    gain: PlaybackGain,
) {
    let deadline = Instant::now() + OPERATION_TIMEOUT * 2;
    loop {
        assert!(Instant::now() < deadline);
        match owner.poll() {
            Some(LoopbackEvent::Active(current)) => {
                assert_eq!(current.child_pid(), initial.child_pid());
                assert_eq!(current.capture(), initial.capture());
                assert_eq!(current.playback(), initial.playback());
                if current.gain() == gain && current.destination() == Some(target) {
                    assert_eq!(current.effective_muted(), gain.muted);
                    println!("confirmed {} {gain:?}", target.identity.name());
                    return;
                }
            }
            None | Some(LoopbackEvent::Switching { .. }) => (),
            event => panic!("{event:?}"),
        }
        thread::sleep(POLL);
    }
}
