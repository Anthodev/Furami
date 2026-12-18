//! One fixed pair per process, one authorization byte on its private pipe.
#[path = "../native_transport.rs"]
mod native_transport;
#[path = "../bridge.rs"]
mod pipewire_bridge;
mod sandbox;

#[path = "../fixed_stream.rs"]
mod fixed_stream;

use std::process::ExitCode;

fn main() -> Result<ExitCode, Box<dyn std::error::Error>> {
    assert!(cfg!(audible_owner) && sandbox::private());
    let args: Vec<_> = std::env::args().skip(1).take(6).collect();
    if args == [sandbox::PROBE] {
        return Ok(ExitCode::from(sandbox::VERSION));
    }
    let [mode, pair @ ..] = args.as_slice() else {
        return Err("missing command".into());
    };
    if mode != "--fixed-v1" {
        return Err("invalid command".into());
    }
    fixed_stream::run(sandbox::REMOTE, pair)
}
