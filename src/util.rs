//! Shared helpers: paths, logging, config, small encoders.
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

pub const ID: &str = "local.applemusic.tp";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub type R<T> = Result<T, String>;

pub trait Es<T> {
    fn es(self) -> R<T>;
}
impl<T, E: std::fmt::Display> Es<T> for Result<T, E> {
    fn es(self) -> R<T> {
        self.map_err(|e| e.to_string())
    }
}

/// Folder containing the executable; all plugin files live beside it.
pub fn root() -> &'static PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."))
    })
}

static LOG: Mutex<Option<PathBuf>> = Mutex::new(None);

pub fn init_log(name: &str) {
    *LOG.lock().unwrap() = Some(root().join(name));
}

fn timestamp() -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = now.as_secs() as i64;
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // Civil date from days since 1970-01-01 (proleptic Gregorian).
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02},{:03}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60,
        now.subsec_millis()
    )
}

pub fn log(level: &str, msg: &str) {
    let guard = LOG.lock().unwrap();
    let Some(path) = guard.as_ref() else { return };
    // Rotating log: 500 kB, two backups.
    if fs::metadata(path).map(|m| m.len() > 500_000).unwrap_or(false) {
        let b1 = PathBuf::from(format!("{}.1", path.display()));
        let b2 = PathBuf::from(format!("{}.2", path.display()));
        let _ = fs::rename(&b1, &b2);
        let _ = fs::rename(path, &b1);
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{} {} {}", timestamp(), level, msg);
    }
}

#[macro_export]
macro_rules! info { ($($a:tt)*) => { $crate::util::log("INFO", &format!($($a)*)) } }
#[macro_export]
macro_rules! warn { ($($a:tt)*) => { $crate::util::log("WARNING", &format!($($a)*)) } }

pub struct Config {
    pub tp_port: u16,
    pub overlay_port: u16,
    pub timeline_interval: f64,
    pub mode_interval: f64,
}

pub fn load_config() -> R<Config> {
    let text = fs::read_to_string(root().join("config.json")).es()?;
    let v: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).es()?;
    let interval = |key: &str, default: f64| -> f64 {
        let value = match v.get(key) {
            Some(serde_json::Value::Number(n)) => n.as_f64(),
            Some(serde_json::Value::String(s)) => s.trim().parse::<f64>().ok(),
            None => Some(default),
            _ => None,
        };
        match value {
            Some(x) if x.is_finite() => x.max(0.0),
            _ => default,
        }
    };
    let port = |key: &str| -> R<u16> {
        v.get(key)
            .and_then(|p| p.as_u64().or_else(|| p.as_str().and_then(|s| s.parse().ok())))
            .and_then(|p| u16::try_from(p).ok())
            .filter(|p| *p != 0)
            .ok_or_else(|| format!("config.json: invalid {key}"))
    };
    // Touch Portal runs on this machine. A non-loopback host is refused, so a
    // tampered config cannot redirect now-playing data or accept remote commands.
    if let Some(host) = v.get("tp_host").and_then(|h| h.as_str()) {
        if !matches!(host, "127.0.0.1" | "localhost" | "::1") {
            warn!("config.json tp_host {host:?} is not loopback; using 127.0.0.1");
        }
    }
    Ok(Config {
        tp_port: port("tp_port")?,
        overlay_port: port("overlay_port")?,
        timeline_interval: interval("tp_timeline_interval_seconds", 1.0),
        mode_interval: interval("tp_mode_interval_seconds", 5.0),
    })
}

pub fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// Short content identifier for cache-busting artwork (not a security hash).
pub fn content_id(data: &[u8]) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in data {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

pub fn fmt_time(s: f64) -> String {
    let n = if s.is_finite() { s.max(0.0) as u64 } else { 0 };
    if n >= 3600 {
        format!("{}:{:02}:{:02}", n / 3600, n / 60 % 60, n % 60)
    } else {
        format!("{}:{:02}", n / 60, n % 60)
    }
}

pub fn clamp(v: f64, lo: f64, hi: f64) -> R<f64> {
    if !v.is_finite() {
        return Err("Invalid numeric input".into());
    }
    Ok(v.max(lo).min(hi))
}

/// Write through a temporary file so a crash cannot leave a truncated file.
pub fn write_atomic(path: &Path, text: &str) -> R<()> {
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    fs::write(&tmp, text).es()?;
    fs::rename(&tmp, path).es()
}

/// Executable path of a process, or None if it cannot be queried.
#[cfg(windows)]
pub fn process_path(pid: u32) -> Option<String> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let result = QueryFullProcessImageNameW(handle, PROCESS_NAME_FORMAT(0), PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(handle);
        result.ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

#[cfg(windows)]
pub fn file_name(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or("").to_string()
}

#[cfg(windows)]
pub fn is_apple_process(pid: u32) -> bool {
    process_path(pid)
        .map(|p| matches!(file_name(&p).to_lowercase().as_str(), "applemusic.exe" | "apple music.exe"))
        .unwrap_or(false)
}

/// Windows string types to a Rust String, replacing invalid UTF-16.
#[cfg(windows)]
pub trait WinStr {
    fn text(&self) -> String;
}
#[cfg(windows)]
impl WinStr for windows::core::BSTR {
    fn text(&self) -> String {
        String::from_utf16_lossy(self)
    }
}
#[cfg(windows)]
impl WinStr for windows::core::HSTRING {
    fn text(&self) -> String {
        self.to_string_lossy()
    }
}
