//! macOS backend. Everything goes through the Music app's own AppleScript
//! interface, run with the system `osascript`: now playing, transport, volume,
//! playlists, shuffle and repeat. Only the Music app is ever addressed, and it
//! is never launched by the plugin. Values that come from Touch Portal are
//! passed as script arguments, never spliced into script text.
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use crate::util::{Es, R};

const OSASCRIPT: &str = "/usr/bin/osascript";
const SIPS: &str = "/usr/bin/sips";
/// ASCII unit separator: field delimiter in script results.
const SEP: char = '\u{1f}';
const NOT_RUNNING: &str = "Open Apple Music first";

/// Volume and mute as last read by the media poll, so the volume worker does
/// not need a script run of its own for every read.
static VOLUME: Mutex<Option<(i64, bool)>> = Mutex::new(None);

/// Run a system tool with a hard time limit and return its standard output.
fn tool(program: &str, args: &[&str], timeout: Duration) -> R<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{program}: {e}"))?;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            String::from_utf8_lossy(&bytes).into_owned()
        })
    };
    let out = drain(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let err = drain(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().es()? {
            break status;
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{program} timed out"));
        }
        thread::sleep(Duration::from_millis(10));
    };
    let (out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
    if status.success() {
        return Ok(out.trim_end_matches(['\r', '\n']).to_string());
    }
    let err = err.trim();
    // -1743: the user has not allowed (or has denied) Automation access.
    if err.contains("-1743") {
        return Err("macOS is blocking control of Music: allow it under System Settings > Privacy & Security > Automation".into());
    }
    if err.contains(NOT_RUNNING) {
        return Err(NOT_RUNNING.into());
    }
    Err(if err.is_empty() { format!("{program} failed") } else { err.chars().take(400).collect() })
}

fn osa(script: &str, args: &[&str], timeout: Duration) -> R<String> {
    let mut all = vec!["-e", script];
    all.extend_from_slice(args);
    tool(OSASCRIPT, &all, timeout)
}

/// AppleScript writes real numbers with the user's decimal separator.
fn number(text: &str) -> f64 {
    text.trim().replace(',', ".").parse().unwrap_or(0.0)
}

fn repeat_name(text: &str) -> Option<&'static str> {
    match text.trim() {
        "off" => Some("Off"),
        "one" => Some("One"),
        "all" => Some("All"),
        _ => None,
    }
}

pub mod media {
    use serde_json::json;

    use super::*;
    use crate::hub::{apply_mode_observation, HUB};
    use crate::icons;
    use crate::text::mode_label;
    use crate::{info, warn};

    const STATE: &str = r#"
if application "Music" is not running then return "off"
set d to (ASCII character 31)
tell application "Music"
	set st to (player state as text)
	set vol to sound volume
	set mu to mute
	set sh to shuffle enabled
	set rp to (song repeat as text)
	set pos to 0
	set du to 0
	set nm to ""
	set ar to ""
	set al to ""
	set tid to ""
	try
		set pos to player position
		if pos is missing value then set pos to 0
	end try
	try
		set t to current track
		set nm to name of t
		set ar to artist of t
		set al to album of t
		set du to duration of t
		if du is missing value then set du to 0
		set tid to (database ID of t) as text
	end try
	return st & d & (vol as text) & d & (mu as text) & d & (sh as text) & d & rp & d & (pos as text) & d & (du as text) & d & nm & d & ar & d & al & d & tid
end tell
"#;

    const ARTWORK: &str = r#"
on run argv
	if application "Music" is not running then return "none"
	tell application "Music"
		try
			set t to current track
			if (count of artworks of t) is 0 then return "none"
			set raw to raw data of artwork 1 of t
		on error
			return "none"
		end try
	end tell
	set f to open for access (POSIX file (item 1 of argv)) with write permission
	try
		set eof f to 0
		write raw to f
		close access f
	on error message
		close access f
		error message
	end try
	return "ok"
end run
"#;

    /// Identity of the track whose artwork is wanted; guards against a slow
    /// artwork read finishing after the track has changed again.
    static TRACK: Mutex<String> = Mutex::new(String::new());

    struct Reading {
        status: &'static str,
        playing: bool,
        volume: i64,
        muted: bool,
        shuffle: bool,
        repeat: Option<&'static str>,
        position: f64,
        duration: f64,
        title: String,
        artist: String,
        album: String,
        id: String,
    }

    /// None when Music is not running.
    fn read() -> R<Option<Reading>> {
        let text = osa(STATE, &[], Duration::from_secs(5))?;
        if text == "off" {
            return Ok(None);
        }
        let f: Vec<&str> = text.split(SEP).collect();
        if f.len() != 11 {
            return Err(format!("unexpected Music reply with {} fields", f.len()));
        }
        let (status, playing) = match f[0].trim() {
            "playing" | "fast forwarding" | "rewinding" => ("Playing", true),
            "paused" => ("Paused", false),
            _ => ("Stopped", false),
        };
        Ok(Some(Reading {
            status,
            playing,
            volume: number(f[1]).round().clamp(0.0, 100.0) as i64,
            muted: f[2].trim() == "true",
            shuffle: f[3].trim() == "true",
            repeat: repeat_name(f[4]),
            position: number(f[5]).max(0.0),
            duration: number(f[6]).max(0.0),
            title: f[7].to_string(),
            artist: f[8].to_string(),
            album: f[9].to_string(),
            id: f[10].to_string(),
        }))
    }

    /// Current track's cover as a 256x256 PNG, or None if Music has none
    /// (common for streamed tracks that are not in the library).
    fn artwork() -> R<Option<Vec<u8>>> {
        let raw = crate::util::root().join("artwork-raw.tmp");
        let png = crate::util::root().join("artwork-256.tmp.png");
        let (raw_s, png_s) = (raw.to_string_lossy().into_owned(), png.to_string_lossy().into_owned());
        let result = (|| -> R<Option<Vec<u8>>> {
            if osa(ARTWORK, &[&raw_s], Duration::from_secs(8))? != "ok" {
                return Ok(None);
            }
            tool(SIPS, &["-s", "format", "png", "-z", "256", "256", &raw_s, "--out", &png_s], Duration::from_secs(8))?;
            let bytes = std::fs::read(&png).es()?;
            if !bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
                return Err("artwork conversion did not produce a PNG".into());
            }
            Ok(Some(bytes))
        })();
        let _ = std::fs::remove_file(&raw);
        let _ = std::fs::remove_file(&png);
        result
    }

    fn fetch_artwork(key: String) {
        thread::spawn(move || match artwork() {
            Ok(Some(art)) => {
                if *TRACK.lock().unwrap() == key {
                    HUB.set_art(art);
                }
            }
            Ok(None) => {}
            Err(e) => warn!("Media artwork: {e}"),
        });
    }

    fn run() {
        let mut last_poll: Option<Instant> = None;
        // Position, duration and play state at the last successful read.
        let mut anchor: Option<(f64, f64, bool, Instant)> = None;
        let mut present = false;
        let mut mode: Option<(bool, &'static str)> = None;
        let mut failing = false;
        loop {
            thread::sleep(Duration::from_millis(250));
            if last_poll.is_some_and(|at| at.elapsed() < Duration::from_millis(1000)) {
                // Between reads, advance the clock locally while playing.
                if let Some((position, duration, true, at)) = anchor {
                    let mut elapsed = position + at.elapsed().as_secs_f64();
                    if duration > 0.0 {
                        elapsed = elapsed.min(duration);
                    }
                    HUB.update(|s| s.elapsed = elapsed);
                }
                continue;
            }
            last_poll = Some(Instant::now());
            let reading = match read() {
                Ok(reading) => {
                    failing = false;
                    reading
                }
                Err(e) => {
                    if !failing {
                        warn!("Media read: {e}");
                        failing = true;
                    }
                    None
                }
            };
            *VOLUME.lock().unwrap() = reading.as_ref().map(|r| (r.volume, r.muted));
            let Some(r) = reading.filter(|r| !r.title.is_empty()) else {
                if present {
                    present = false;
                    anchor = None;
                    TRACK.lock().unwrap().clear();
                    HUB.clear_media();
                    info!("No current track in Music; retained confirmed mode");
                }
                continue;
            };
            anchor = Some((r.position, r.duration, r.playing, Instant::now()));
            if let Some(repeat) = r.repeat {
                if mode != Some((r.shuffle, repeat)) || HUB.state().mode == "Unknown" {
                    mode = Some((r.shuffle, repeat));
                    apply_mode_observation(&json!({
                        "mode": mode_label(Some(r.shuffle), Some(repeat)), "shuffle": r.shuffle, "repeat_mode": repeat,
                    }));
                }
            }
            let key = format!("{}{SEP}{}{SEP}{}{SEP}{}", r.id, r.title, r.artist, r.album);
            let changed = {
                let mut track = TRACK.lock().unwrap();
                let changed = *track != key;
                if changed {
                    *track = key.clone();
                }
                changed
            };
            if !present {
                info!("Media connected to Music");
            }
            present = true;
            let elapsed = if r.duration > 0.0 { r.position.min(r.duration) } else { r.position };
            HUB.update(|s| {
                s.connected = true;
                s.playing = r.playing;
                s.status = r.status.into();
                s.elapsed = elapsed;
                s.duration = r.duration;
                if changed {
                    s.title = r.title.clone();
                    s.artist = r.artist.clone();
                    s.album = r.album.clone();
                }
            });
            if changed {
                // A new track must not keep an unrelated cover while its own loads.
                HUB.set_art(icons::icon("art").to_vec());
                info!("Media track metadata changed");
                fetch_artwork(key);
            }
        }
    }

    pub fn start() {
        thread::spawn(run);
    }

    const SEEK: &str = r#"
on run argv
	if application "Music" is not running then error "Open Apple Music first"
	tell application "Music"
		set du to duration of current track
		set player position to (du * ((item 1 of argv) as integer) / 10000)
	end tell
end run
"#;

    /// Transport commands, run on the command worker thread.
    #[derive(Default)]
    pub struct Commands;

    impl Commands {
        pub fn command(&mut self, op: &str) -> R<()> {
            let verb = match op {
                "toggle" => "playpause",
                "play" => "play",
                "pause" => "pause",
                "next" => "next track",
                "previous" => "previous track",
                _ => return Err(format!("Unknown command {op}")),
            };
            let script = format!(
                "if application \"Music\" is not running then error \"{NOT_RUNNING}\"\ntell application \"Music\" to {verb}"
            );
            osa(&script, &[], Duration::from_secs(5)).map(|_| ())
        }

        pub fn seek(&mut self, percent: f64) -> R<()> {
            // Hundredths of a percent as an integer: no locale-dependent decimals.
            let scaled = (crate::util::clamp(percent, 0.0, 100.0)? * 100.0).round() as i64;
            osa(SEEK, &[&scaled.to_string()], Duration::from_secs(5)).map(|_| ())
        }
    }
}

pub mod audio {
    use serde_json::json;

    use super::*;
    use crate::util::{clamp, root};

    const READ: &str = r#"
if application "Music" is not running then return "off"
tell application "Music" to return (sound volume as text) & (ASCII character 31) & (mute as text)
"#;

    const SET: &str = r#"
on run argv
	if application "Music" is not running then return "off"
	tell application "Music"
		set sound volume to ((item 1 of argv) as integer)
		set mute to false
		return (sound volume as text) & (ASCII character 31) & (mute as text)
	end tell
end run
"#;

    const MUTE: &str = r#"
if application "Music" is not running then return "off"
tell application "Music"
	set mute to not mute
	return (sound volume as text) & (ASCII character 31) & (mute as text)
end tell
"#;

    /// Volume and mute of the Music app itself, never the system output volume.
    pub struct Audio;

    fn parse(text: &str) -> R<Option<(i64, bool)>> {
        if text == "off" {
            return Ok(None);
        }
        let (volume, muted) = text.split_once(SEP).ok_or("unexpected Music volume reply")?;
        Ok(Some((number(volume).round().clamp(0.0, 100.0) as i64, muted.trim() == "true")))
    }

    fn query(script: &str, args: &[&str]) -> R<Option<(i64, bool)>> {
        let reading = parse(&osa(script, args, Duration::from_secs(5))?)?;
        *VOLUME.lock().unwrap() = reading;
        Ok(reading)
    }

    impl Audio {
        pub fn load() -> Self {
            Audio
        }

        /// `op` is read, set, delta, mute or diagnostic. Returns (volume %, muted),
        /// or (None, None) when Music is not running.
        pub fn run(&mut self, op: &str, value: Option<f64>) -> R<(Option<i64>, Option<bool>)> {
            let reading = match op {
                "read" => match *VOLUME.lock().unwrap() {
                    Some(cached) => Some(cached),
                    None => query(READ, &[])?,
                },
                "set" | "delta" => {
                    let value = value.ok_or("Invalid numeric input")?;
                    let percent = if op == "set" {
                        value
                    } else {
                        match query(READ, &[])? {
                            Some((current, _)) => current as f64 + value,
                            None => return Ok((None, None)),
                        }
                    };
                    let target = clamp(percent, 0.0, 100.0)?.round() as i64;
                    query(SET, &[&target.to_string()])?
                }
                "mute" => query(MUTE, &[])?,
                "diagnostic" => {
                    let reading = query(READ, &[]);
                    let report = match &reading {
                        Ok(Some((volume, muted))) => json!({"running": true, "volume": volume, "muted": muted}),
                        Ok(None) => json!({"running": false}),
                        Err(e) => json!({"error": e}),
                    };
                    let text = serde_json::to_string_pretty(&report).unwrap_or_default();
                    let _ = std::fs::write(root().join("audio-diagnostic.json"), text);
                    return Ok((Some(matches!(reading, Ok(Some(_))) as i64), None));
                }
                _ => return Err(format!("Unknown audio operation {op}")),
            };
            Ok(match reading {
                Some((volume, muted)) => (Some(volume), Some(muted)),
                None => (None, None),
            })
        }
    }
}

/// Playlist and shuffle/repeat operations. Named after the Windows module it
/// stands in for; on macOS no UI automation is involved.
pub mod uia {
    use serde_json::{json, Value};

    use super::*;
    use crate::text::{mode_label, mode_target, MODE_ACTIONS};
    use crate::util::root;

    const LIST: &str = r#"
if application "Music" is not running then error "Open Apple Music first"
tell application "Music" to set names to name of (every user playlist whose special kind is none)
set AppleScript's text item delimiters to linefeed
return names as text
"#;

    const PLAY: &str = r#"
on run argv
	if application "Music" is not running then error "Open Apple Music first"
	tell application "Music" to play (first user playlist whose name is (item 1 of argv))
end run
"#;

    const MODE_READ: &str = r#"
if application "Music" is not running then error "Open Apple Music first"
tell application "Music" to return (shuffle enabled as text) & (ASCII character 31) & (song repeat as text)
"#;

    const MODE_SET: &str = r#"
on run argv
	if application "Music" is not running then error "Open Apple Music first"
	tell application "Music"
		set shuffle enabled to ((item 1 of argv) is "true")
		set r to item 2 of argv
		if r is "all" then
			set song repeat to all
		else if r is "one" then
			set song repeat to one
		else
			set song repeat to off
		end if
	end tell
end run
"#;

    const LIMIT: Duration = Duration::from_secs(10);

    fn mode() -> R<(bool, &'static str)> {
        let text = osa(MODE_READ, &[], LIMIT)?;
        let (shuffle, repeat) = text.split_once(SEP).ok_or("unexpected Music mode reply")?;
        let repeat = repeat_name(repeat).ok_or("Cannot determine current shuffle/repeat state")?;
        Ok((shuffle.trim() == "true", repeat))
    }

    fn playlists() -> R<Vec<String>> {
        Ok(osa(LIST, &[], LIMIT)?.lines().map(str::trim).filter(|n| !n.is_empty()).map(str::to_string).collect())
    }

    pub fn run(op: &str, choice: Option<&str>) -> R<Value> {
        if MODE_ACTIONS.contains(&op) || op == "mode_read" {
            let (mut shuffle, mut repeat) = mode()?;
            if op != "mode_read" {
                let (want_shuffle, want_repeat) = mode_target(op, Some(shuffle), Some(repeat))?;
                osa(MODE_SET, &[&want_shuffle.to_string(), &want_repeat.to_lowercase()], LIMIT)?;
                (shuffle, repeat) = mode()?;
                if (shuffle, repeat) != (want_shuffle, want_repeat) {
                    return Err("Apple Music did not confirm the shuffle/repeat change".into());
                }
            }
            return Ok(json!({"shuffle": shuffle, "repeat_mode": repeat, "mode": mode_label(Some(shuffle), Some(repeat))}));
        }
        match op {
            "list" => Ok(json!(playlists()?)),
            "play" => {
                let playlist = choice.ok_or("No playlist given")?;
                osa(PLAY, &[playlist], LIMIT)?;
                Ok(json!({"playlist": playlist, "method": "applescript"}))
            }
            "diagnostic" => {
                let report = json!({
                    "playlists": playlists().map_err(|e| json!(e)).map(|p| json!(p)).unwrap_or_else(|e| e),
                    "mode": mode().map(|(s, r)| json!({"shuffle": s, "repeat_mode": r})).unwrap_or_else(|e| json!(e)),
                });
                let text = serde_json::to_string_pretty(&report).unwrap_or_default();
                std::fs::write(root().join("mac-diagnostic.json"), text).es()?;
                Ok(json!([]))
            }
            _ => Err(format!("Unknown operation {op}")),
        }
    }
}
