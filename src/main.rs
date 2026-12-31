//! Apple Music for Touch Portal, native bridge for Windows and macOS. Local-only.
//!
//!   AppleMusicTP.exe                      run as the Touch Portal plugin
//!   AppleMusicTP.exe --uia <op> [choice]  one UI Automation operation (internal)
//!   AppleMusicTP.exe --audio-diagnostic   write audio-diagnostic.json
#![windows_subsystem = "windows"]

#[cfg(not(any(windows, target_os = "macos")))]
compile_error!("Apple Music for Touch Portal supports Windows and macOS only");

#[cfg(windows)]
mod audio;
mod hub;
mod icons;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(windows)]
mod media;
mod overlay;
#[cfg(any(not(windows), test))]
mod png;
mod portal;
mod text;
#[cfg(windows)]
mod uia;
mod util;

// The macOS backend provides the same three interfaces as the Windows modules.
#[cfg(target_os = "macos")]
use mac::{audio, media, uia};

/// Join the process-wide multithreaded COM apartment (needed on every thread
/// that touches WinRT, Core Audio or UI Automation).
#[cfg(windows)]
pub fn com_init() {
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

#[cfg(not(windows))]
pub fn com_init() {}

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
