//! Standalone exercise of the test-only native owner. No app entrypoint.
#[path = "../native_transport.rs"]
mod native_transport;
#[path = "../bridge.rs"]
mod pipewire_bridge;

use std::{
    ffi::CString,
    io::{self, Read},
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use native_transport::NativeTransport;

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [remote, serial, quantum] = args.as_slice() else {
        return Err("usage: native_canary <remote> <source-serial> <callback-ceiling>".into());
    };
    if std::env::current_dir()? != std::path::Path::new("/canary")
        || std::env::var("PIPEWIRE_RUNTIME_DIR").as_deref() != Ok("/canary/runtime")
        || !matches!(
            remote.as_str(),
            "furami-native-canary" | "absent-private-remote"
        )
        || ["/run", "/dev/snd", "/home", "/sys", "/etc"]
            .iter()
            .any(|p| std::path::Path::new(p).exists())
    {
        return Err("private canary sandbox required".into());
    }
    let remote = CString::new(remote.as_str())?;
    let serial = CString::new(serial.parse::<u64>()?.to_string())?;
    let pid = std::process::id();
    let mut transport = NativeTransport::open(
        &remote,
        c"Furami native canary",
        &CString::new(format!("input.furami-loopback-{pid}"))?,
        &CString::new(format!("output.furami-loopback-{pid}"))?,
        &serial,
        native_transport::Labels {
            capture_media: c"furami-canary.capture",
            playback_media: c"furami-canary.playback",
            parking: c"furami-canary.parked",
            rate: c"1/48000",
        },
        quantum.parse()?,
    )?;

    // Only the private supervisor may admit; EOF or malformed input cancels.
    let authorized = Arc::new(AtomicBool::new(false));
    let stdin_authorized = Arc::clone(&authorized);
    let stopped = Arc::new(AtomicBool::new(false));
    let stdin_stopped = Arc::clone(&stopped);
    thread::spawn(move || {
        let mut byte = [0];
        if matches!(io::stdin().read(&mut byte), Ok(1)) && byte == [b'A'] {
            stdin_authorized.store(true, Ordering::Release);
            let _ = io::stdin().read(&mut byte);
        }
        stdin_stopped.store(true, Ordering::Release);
    });
    let result = loop {
        if stopped.load(Ordering::Acquire) {
            break Ok(());
        }
        if authorized.swap(false, Ordering::Acquire) {
            transport.admit();
        }
        if let Err(error) = transport.dispatch() {
            break Err(error);
        }
    };
    let stats = transport.stats();
    let played = stats.frames_played;
    println!(
        "native: capture_max={} playback_max={} frames_played={} underruns={}",
        stats.capture_max, stats.playback_max, played, stats.underruns
    );
    drop(transport);
    result?;
    if played == 0 {
        return Err("no captured PCM reached playback".into());
    }
    Ok(())
}

fn main() -> ExitCode {
    if let Err(error) = run() {
        eprintln!("native transport: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
