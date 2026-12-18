//! One immutable pair. The owner alone can arm PCM over the child pipe.
use crate::native_transport::{Labels, NativeTransport};
use std::{
    ffi::CString,
    io::{self, Read},
    num::{NonZeroU32, NonZeroU64},
    process::ExitCode,
    thread,
};

pub(crate) fn run(remote: &str, args: &[String]) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let [source, sink, rate, app] = args else {
        return Err("invalid fixed pair".into());
    };
    if !app.starts_with("furami.")
        || app.len() > 128
        || !app.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.')
    {
        return Err("invalid request".into());
    }
    let source = source.parse::<NonZeroU64>()?;
    let sink = sink.parse::<NonZeroU64>()?;
    let rate = rate.parse::<NonZeroU32>()?;
    if source == sink {
        return Err("identical endpoints".into());
    }
    // A compatible child still cannot connect until its owner opens the pipe.
    let mut start = [0];
    io::stdin().read_exact(&mut start)?;
    if start != *b"O" {
        return Err("missing open permit".into());
    }
    let pid = std::process::id();
    let mut transport = NativeTransport::open(
        &CString::new(remote)?,
        &CString::new(app.as_str())?,
        &CString::new(format!("input.furami-loopback-{pid}"))?,
        &CString::new(format!("output.furami-loopback-{pid}"))?,
        &CString::new(source.to_string())?,
        Labels {
            capture_media: &CString::new(format!("{app}.capture"))?,
            playback_media: &CString::new(format!("{app}.playback"))?,
            parking: &CString::new(sink.to_string())?,
            rate: &CString::new(format!("1/{rate}"))?,
        },
        4096,
    )?;
    let permit = thread::spawn(|| {
        let mut byte = [0];
        io::stdin().read_exact(&mut byte).is_ok() && byte == *b"A"
    });
    while !permit.is_finished() {
        transport.dispatch()?;
    }
    assert_eq!(transport.stats().frames_played, 0);
    if !permit.join().unwrap_or(false) {
        return Err("not authorized".into());
    }
    transport.arm_fixed()?;
    let eof = thread::spawn(|| io::stdin().read(&mut [0]));
    while !eof.is_finished() {
        transport.dispatch()?;
    }
    Ok(ExitCode::SUCCESS)
}
