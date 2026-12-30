//! Apple Music for Touch Portal, native Windows bridge. Local-only.
//!
//!   AppleMusicTP.exe                      run as the Touch Portal plugin
//!   AppleMusicTP.exe --uia <op> [choice]  one UI Automation operation (internal)
//!   AppleMusicTP.exe --audio-diagnostic   write audio-diagnostic.json
#![windows_subsystem = "windows"]

mod audio;
mod hub;
mod icons;
mod media;
mod overlay;
mod portal;
mod text;
mod uia;
mod util;

use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

/// Join the process-wide multithreaded COM apartment (needed on every thread
/// that touches WinRT, Core Audio or UI Automation).
pub fn com_init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    com_init();
    match args.first().map(String::as_str) {
        Some("--uia") if args.len() >= 2 => {
            util::init_log("uia-worker.log");
            match uia::run(&args[1], args.get(2).map(String::as_str)) {
                Ok(result) => println!("{result}"),
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
        }
        Some("--audio-diagnostic") => {
            util::init_log("plugin.log");
            match audio::Audio::load().run("diagnostic", None) {
                Ok((count, _)) => println!("Apple Music audio sessions matched: {}", count.unwrap_or(0)),
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
        }
        _ => serve(),
    }
}

fn serve() {
    util::init_log("plugin.log");
    let cfg = match util::load_config() {
        Ok(cfg) => cfg,
        Err(e) => {
            warn!("Cannot start: {e}");
            let _ = std::fs::write(util::root().join("startup-error.txt"), format!("{e}\r\n"));
            std::process::exit(1);
        }
    };
    if hub::restore_cached_mode() {
        info!("Restored last confirmed mode; initial live check still pending");
    }
    info!(
        "Native {}: config={}; TP timeline interval={}; mode scan interval={}",
        util::VERSION,
        util::root().join("config.json").display(),
        cfg.timeline_interval,
        cfg.mode_interval
    );
    match overlay::start(cfg.overlay_port) {
        Ok(()) => info!("OBS overlay: http://127.0.0.1:{}/overlay", cfg.overlay_port),
        Err(e) => warn!("OBS overlay unavailable on port {}: {e}", cfg.overlay_port),
    }
    media::start();
    portal::Portal::start(cfg).run();
    info!("Touch Portal asked the plugin to close");
}
