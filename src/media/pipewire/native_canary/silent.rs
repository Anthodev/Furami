//! Private owner fixture. Unlike main.rs this binary cannot admit PCM.
#[path = "../native_transport.rs"]
mod native_transport;
#[path = "../bridge.rs"]
mod pipewire_bridge;
mod sandbox;

use native_transport::{Labels, NativeTransport};
use std::{
    ffi::CString,
    io::{self, Read},
    process::ExitCode,
    thread,
};

fn main() -> Result<ExitCode, Box<dyn std::error::Error>> {
    if !sandbox::private() {
        return Err("private graph required".into());
    }
    let args: Vec<_> = std::env::args().skip(1).take(5).collect();
    if args == [sandbox::PROBE] {
        return Ok(ExitCode::from(sandbox::VERSION));
    }
    let [mode, serial, rate, app] = args.as_slice() else {
        return Err("invalid request".into());
    };
    let serial = serial.parse::<std::num::NonZeroU64>()?;
    let rate = rate.parse::<std::num::NonZeroU32>()?;
    if mode != "--silent-v1"
        || !app.starts_with("furami.")
        || app.len() > 128
        || !app.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.')
    {
        return Err("invalid silent request".into());
    }
    let pid = std::process::id();
    let mut transport = NativeTransport::open(
        &CString::new(sandbox::REMOTE)?,
        &CString::new(app.as_str())?,
        &CString::new(format!("input.furami-loopback-{pid}"))?,
        &CString::new(format!("output.furami-loopback-{pid}"))?,
        &CString::new(serial.to_string())?,
        Labels {
            capture_media: &CString::new(format!("{app}.capture"))?,
            playback_media: &CString::new(format!("{app}.playback"))?,
            parking: &CString::new(format!("{app}.unlinked"))?,
            rate: &CString::new(format!("1/{rate}"))?,
        },
        4096,
    )?;
    // EOF cancels. No byte (including the audio canary's 'A') is valid.
    let stop = thread::spawn(|| io::stdin().read(&mut [0]));
    while !stop.is_finished() {
        transport.dispatch()?;
    }
    assert_eq!(transport.stats().frames_played, 0);
    drop(transport);
    match stop.join() {
        Ok(Ok(0)) => Ok(ExitCode::SUCCESS),
        _ => Err("unexpected control input".into()),
    }
}
