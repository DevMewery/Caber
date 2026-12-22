//! Explicit local microphone test, with no network or disk recording.
use sorcery_audio::{
    device::{DeviceOptions, hosts, list_devices},
    engine::Controls,
    worker::{Command, start},
};
use sorcery_proto::packets::Profile;
use std::{sync::atomic::Ordering, thread, time::Duration};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if !args.iter().any(|a| a == "--monitor") {
        for host in hosts() {
            println!("{}: {:?}", host.name(), list_devices(host));
        }
        println!("Use headphones and --monitor [host name] to start 5 s of local playback.");
        return Ok(());
    }
    let mut options = DeviceOptions::default();
    if let Some(name) = args.iter().find(|a| !a.starts_with("--")) {
        options.host = Some(
            hosts()
                .into_iter()
                .find(|h| h.name().eq_ignore_ascii_case(name))
                .ok_or("host unavailable")?,
        );
    }
    let (audio, mut port) = start(&options, Profile::Voice, 32)?;
    let controls = Controls {
        monitor: true,
        ..Default::default()
    };
    port.command(Command::Controls(controls))
        .map_err(|_| "control queue full")?;
    for _ in 0..20 {
        thread::sleep(Duration::from_millis(250));
        if !audio.is_running() {
            return Err("DSP thread stopped".into());
        }
        println!("{}: {:.1} dBFS", audio.streams.host.name(), port.dbfs());
    }
    let stats = &audio.streams.stats;
    println!(
        "{stats:?}; DSP errors={}, drops={}",
        port.errors(),
        port.dropped()
    );
    if stats.errors.load(Ordering::Relaxed) != 0
        || port.errors() != 0
        || stats.output_quantum.load(Ordering::Relaxed) == 0
    {
        return Err("duplex test failed".into());
    }
    Ok(())
}
