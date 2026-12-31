//! Touch Portal plugin connection: actions and connectors in, states out.
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpStream};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::audio::Audio;
use crate::hub::{apply_mode_observation, State, HUB};
use crate::icons::icon;
use crate::media::Commands;
use crate::text::MODE_ACTIONS;
use crate::util::{b64, clamp, fmt_time, Config, Es, ID, R};
use crate::{info, warn};

const AUDIO_GRACE: Duration = Duration::from_secs(5);
const TIMELINE_STATES: [&str; 3] = ["elapsed", "remaining", "progress"];
const CONNECTORS: [(&str, &str, &str); 4] = [
    ("local.applemusic.tp.connector.volume.slider", "volume", "slider"),
    ("local.applemusic.tp.connector.volume.dial", "volume", "dial"),
    ("local.applemusic.tp.connector.seek.slider", "seek", "slider"),
    ("local.applemusic.tp.connector.seek.dial", "seek", "dial"),
];

fn connector(cid: &str) -> Option<(&'static str, &'static str)> {
    CONNECTORS.iter().find(|c| c.0 == cid).map(|c| (c.1, c.2))
}

fn connector_key(raw: &str) -> &str {
    let key = raw.strip_prefix(&format!("pc_{ID}_")).unwrap_or(raw);
    key.split('|').next().unwrap_or(key)
}

enum Job {
    Op(String, Option<Value>),
    /// Latest slider/dial position for a target; the value lives in `pending_values`.
    Absolute(&'static str, u64),
}

#[derive(Default)]
struct Inner {
    writer: Option<TcpStream>,
    error: String,
    choices: Vec<String>,
    choices_published: bool,
    refresh_pending: bool,
    play_generation: u64,
    mode_generation: u64,
    connector_ids: HashMap<String, Option<String>>,
    connector_sent: HashMap<String, f64>,
    connector_hold: HashMap<&'static str, Instant>,
    pending: HashMap<&'static str, u64>,
    pending_values: HashMap<u64, f64>,
    next_job: u64,
    timeline_force_at: Option<Instant>,
    ui_busy: bool,
    ui_queued: usize,
    mode_initialised: bool,
    audio_missing_since: Option<Instant>,
}

pub struct Portal {
    cfg: Config,
    inner: Mutex<Inner>,
    jobs: SyncSender<Job>,
    ui_jobs: SyncSender<Job>,
    audio_jobs: SyncSender<Job>,
    wake_flag: Mutex<bool>,
    wake_cond: Condvar,
    stop: AtomicBool,
    /// Set when an explicit UI command arrives, to abandon a background mode scan.
    mode_cancel: AtomicBool,
}

/// Run one playlist or shuffle/repeat operation in a child process with a hard
/// time limit (UI Automation on Windows, AppleScript on macOS).
fn ui_job(op: &str, choice: Option<&str>, cancel: Option<&AtomicBool>) -> R<Value> {
    let timeout = Duration::from_secs(match op {
        "diagnostic" | "play" => 35,
        "mode_read" => 6,
        _ if MODE_ACTIONS.contains(&op) => 20,
        _ => 22,
    });
    let mut command = Command::new(std::env::current_exe().es()?);
    command.arg("--uia").arg(op);
    if let Some(choice) = choice {
        command.arg(choice);
    }
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().es()?;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        thread::spawn(move || {
            let mut text = String::new();
            if let Some(mut pipe) = pipe {
                let mut bytes = Vec::new();
                let _ = pipe.read_to_end(&mut bytes);
                text = String::from_utf8_lossy(&bytes).into_owned();
            }
            text
        })
    };
    let out = drain(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let err = drain(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().es()? {
            break status;
        }
        let cancelled = cancel.is_some_and(|c| c.load(Ordering::SeqCst));
        if cancelled || started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(if cancelled { "cancelled".into() } else { "Apple Music UI Automation timed out; run Diagnostic.cmd".into() });
        }
        thread::sleep(Duration::from_millis(15));
    };
    let (out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
    if !status.success() {
        let message = err.trim();
        let tail: String = message.chars().rev().take(1500).collect::<Vec<_>>().into_iter().rev().collect();
        return Err(if tail.is_empty() { "Apple Music UI Automation failed".into() } else { tail });
    }
    serde_json::from_str(out.lines().last().unwrap_or("")).es()
}

fn number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

pub const ART_SETTING: &str = "Save album artwork to artwork.png";

/// Touch Portal sends plugin settings as a list of single-entry objects.
fn setting<'a>(values: Option<&'a Value>, name: &str) -> Option<&'a str> {
    values?.as_array()?.iter().find_map(|entry| entry.get(name)?.as_str())
}

fn is_on(value: &str) -> bool {
    matches!(value.trim().to_lowercase().as_str(), "on" | "true" | "yes" | "1" | "enabled")
}

fn apply_settings(values: Option<&Value>) {
    let Some(value) = setting(values, ART_SETTING) else { return };
    let enabled = is_on(value);
    if HUB.save_art_file(enabled) {
        info!("Setting {ART_SETTING:?} received as {value:?}");
        if enabled {
            info!("Artwork file enabled: {}", crate::hub::art_file().display());
        } else {
            info!("Artwork file disabled; artwork.png removed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_values() {
        let values = json!([{"Other": "x"}, {ART_SETTING: " on "}]);
        assert_eq!(setting(Some(&values), ART_SETTING), Some(" on "));
        assert_eq!(setting(Some(&values), "Missing"), None);
        assert_eq!(setting(None, ART_SETTING), None);
        assert!(is_on("On") && is_on("TRUE") && is_on(" 1 "));
        assert!(!is_on("Off") && !is_on("") && !is_on("no"));
    }
}

impl Portal {
    pub fn start(cfg: Config) -> Arc<Self> {
        let (jobs, jobs_rx) = sync_channel(50);
        let (ui_jobs, ui_rx) = sync_channel(10);
        let (audio_jobs, audio_rx) = sync_channel(30);
        let portal = Arc::new(Portal {
            cfg,
            inner: Mutex::new(Inner::default()),
            jobs,
            ui_jobs,
            audio_jobs,
            wake_flag: Mutex::new(false),
            wake_cond: Condvar::new(),
            stop: AtomicBool::new(false),
            mode_cancel: AtomicBool::new(false),
        });
        let spawn = |f: fn(Arc<Portal>, Receiver<Job>), rx: Receiver<Job>| {
            let p = portal.clone();
            thread::spawn(move || {
                crate::com_init();
                f(p, rx)
            });
        };
        spawn(Portal::transport_worker, jobs_rx);
        spawn(Portal::ui_worker, ui_rx);
        spawn(Portal::audio_worker, audio_rx);
        let p = portal.clone();
        thread::spawn(move || p.mode_loop());
        portal
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap()
    }

    fn wake(&self) {
        *self.wake_flag.lock().unwrap() = true;
        self.wake_cond.notify_all();
    }

    fn wait_wake(&self, timeout: Duration) {
        let guard = self.wake_flag.lock().unwrap();
        let (mut guard, _) = self.wake_cond.wait_timeout_while(guard, timeout, |woken| !*woken).unwrap();
        *guard = false;
    }

    fn send(&self, msg: &Value) {
        let mut inner = self.lock();
        if let Some(writer) = inner.writer.as_mut() {
            let line = format!("{msg}\n");
            if writer.write_all(line.as_bytes()).is_err() {
                let _ = writer.shutdown(Shutdown::Both);
            }
        }
    }

    // ------------------------------------------------------------ inbound

    fn enqueue(&self, op: &str, value: Option<Value>) {
        let ui = matches!(op, "refresh" | "playlist" | "diagnostic" | "mode_read") || MODE_ACTIONS.contains(&op);
        let audio = matches!(op, "volume" | "delta" | "mute" | "audio_diagnostic");
        let transport = matches!(op, "toggle" | "play" | "pause" | "next" | "previous" | "overlay");
        if !(ui || audio || transport) {
            return;
        }
        let mut inner = self.lock();
        if op == "refresh" && inner.refresh_pending {
            return;
        }
        let queue = if ui { &self.ui_jobs } else if audio { &self.audio_jobs } else { &self.jobs };
        if queue.try_send(Job::Op(op.to_string(), value)).is_err() {
            inner.error = "Action queue full".into();
            return;
        }
        if ui {
            inner.ui_queued += 1;
            inner.mode_generation += 1;
            self.mode_cancel.store(true, Ordering::SeqCst);
        }
        // Preserve relative commands and transport ordering across drag updates.
        if audio {
            inner.pending.remove("volume");
        }
        if transport {
            inner.pending.remove("seek");
        }
        if matches!(op, "playlist" | "toggle" | "play" | "pause" | "next" | "previous") {
            inner.play_generation += 1;
        }
        if op == "refresh" {
            inner.refresh_pending = true;
        }
    }

    /// Replace the latest queued absolute position instead of accumulating drag events.
    fn enqueue_absolute(&self, target: &'static str, value: f64) {
        let mut inner = self.lock();
        if let Some(id) = inner.pending.get(target).copied() {
            inner.pending_values.insert(id, value);
            return;
        }
        inner.next_job += 1;
        let id = inner.next_job;
        let queue = if target == "volume" { &self.audio_jobs } else { &self.jobs };
        if queue.try_send(Job::Absolute(target, id)).is_err() {
            inner.error = "Control queue full".into();
            return;
        }
        inner.pending.insert(target, id);
        inner.pending_values.insert(id, value);
    }

    fn receive(&self, msg: &Value) {
        let text = |key: &str| msg.get(key).and_then(Value::as_str).unwrap_or("");
        let ours = msg.get("pluginId").and_then(Value::as_str).unwrap_or(ID) == ID;
        match text("type") {
            "closePlugin" => self.stop.store(true, Ordering::SeqCst),
            "settings" => apply_settings(msg.get("values")),
            "shortConnectorIdNotification" if ours => {
                let cid = connector_key(text("connectorId")).to_string();
                let short = text("shortId");
                if connector(&cid).is_some() && !short.is_empty() {
                    let mut inner = self.lock();
                    if inner.connector_ids.get(&cid).and_then(|s| s.as_deref()) != Some(short) {
                        inner.connector_ids.insert(cid.clone(), Some(short.to_string()));
                        inner.connector_sent.remove(&cid);
                        drop(inner);
                        self.wake();
                    }
                }
            }
            "connectorChange" if ours => {
                let cid = connector_key(text("connectorId")).to_string();
                let Some((target, kind)) = connector(&cid) else { return };
                let raw = if kind == "dial" { msg.get("valueDecimal").or_else(|| msg.get("value")) } else { msg.get("value") };
                let Some(value) = number(raw).and_then(|v| clamp(v, 0.0, 100.0).ok()) else { return };
                self.lock().connector_ids.entry(cid).or_insert(None);
                self.enqueue_absolute(target, value);
            }
            "action" => {
                let Some(op) = text("actionId").strip_prefix(&format!("{ID}.action.")) else { return };
                let value = msg.get("data").and_then(|d| d.get(0)).and_then(|d| d.get("value")).cloned();
                self.enqueue(op, value);
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------ workers

    /// Shared bookkeeping around one job: connector holds, error state, logging.
    fn run_job(&self, job: Job, exec: &mut dyn FnMut(&str, Option<&Value>) -> R<()>) -> (String, R<()>) {
        let (op, value) = match job {
            Job::Op(op, value) => (op, value),
            Job::Absolute(target, id) => {
                let mut inner = self.lock();
                if inner.pending.get(target) == Some(&id) {
                    inner.pending.remove(target);
                }
                match inner.pending_values.remove(&id) {
                    Some(v) => (target.to_string(), Some(Value::from(v))),
                    None => return (target.to_string(), Ok(())),
                }
            }
        };
        let hold = match op.as_str() {
            "volume" => Some("volume"),
            "seek" => Some("seek"),
            _ => None,
        };
        if let Some(target) = hold {
            self.lock().connector_hold.insert(target, Instant::now() + Duration::from_secs(10));
        }
        let began = Instant::now();
        let result = exec(&op, value.as_ref());
        let playlist_op = matches!(op.as_str(), "refresh" | "playlist" | "diagnostic");
        {
            let mut inner = self.lock();
            match &result {
                Ok(()) => {
                    if op != "mode_read" && (playlist_op || !inner.error.starts_with("Playlist:")) {
                        inner.error.clear();
                    }
                    info!("Action completed: {op} ({:.0} ms)", began.elapsed().as_secs_f64() * 1000.0);
                }
                Err(e) => {
                    if op != "mode_read" {
                        inner.error = format!("{}{e}", if playlist_op { "Playlist: " } else { "" });
                    }
                    warn!("Action {op}: {e}");
                }
            }
            if op == "refresh" {
                inner.refresh_pending = false;
            }
            if let Some(target) = hold {
                let settle = Duration::from_millis(if target == "seek" { 600 } else { 100 });
                inner.connector_hold.insert(target, Instant::now() + settle);
            }
        }
        self.wake();
        (op, result)
    }

    fn transport_worker(self: Arc<Self>, rx: Receiver<Job>) {
        let mut commands = Commands::default();
        for job in rx {
            let _ = self.run_job(job, &mut |op, value| match op {
                "toggle" | "play" | "pause" | "next" | "previous" => commands.command(op),
                "seek" => {
                    commands.seek(number(value).ok_or("Invalid numeric input")?)?;
                    self.lock().timeline_force_at = Some(Instant::now() + Duration::from_millis(700));
                    Ok(())
                }
                "overlay" => match value.and_then(Value::as_str) {
                    Some(mode @ ("show" | "hide" | "toggle")) => {
                        HUB.visible(mode);
                        Ok(())
                    }
                    _ => Err("Invalid visibility mode".into()),
                },
                _ => Ok(()),
            });
        }
    }

    fn refresh(&self) -> R<()> {
        let listed = ui_job("list", None, None)?;
        let choices: Vec<String> = listed.as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default();
        let publish = {
            let inner = self.lock();
            choices != inner.choices || !inner.choices_published
        };
        if publish {
            let shown = if choices.is_empty() { vec!["(No visible playlists)".to_string()] } else { choices.clone() };
            self.send(&json!({"type": "choiceUpdate", "id": format!("{ID}.data.playlist"), "value": shown}));
        }
        let mut inner = self.lock();
        inner.choices_published |= publish;
        inner.choices = choices;
        if inner.choices.is_empty() {
            return Err("No playlists visible; expand Playlists in Apple Music and refresh. Run Diagnostic.cmd".into());
        }
        Ok(())
    }

    fn apply_mode(&self, result: &Value) {
        if apply_mode_observation(result) {
            self.lock().mode_initialised = true;
        }
    }

    fn ui_worker(self: Arc<Self>, rx: Receiver<Job>) {
        for job in rx {
            {
                let mut inner = self.lock();
                inner.ui_busy = true;
                inner.ui_queued = inner.ui_queued.saturating_sub(1);
            }
            let (op, result) = self.run_job(job, &mut |op, value| match op {
                "refresh" => self.refresh(),
                "playlist" => {
                    let generation = self.lock().play_generation;
                    let before = HUB.state();
                    let choice = value.and_then(Value::as_str).ok_or("Playlist not visible; expand Playlists and refresh")?;
                    let result = ui_job("play", Some(choice), None)?;
                    info!("Playlist activation result: {result}");
                    if generation == self.lock().play_generation {
                        let portal = self.clone();
                        thread::spawn(move || portal.verify_playlist(before, generation));
                    }
                    Ok(())
                }
                "diagnostic" => ui_job("diagnostic", None, None).map(|_| ()),
                _ => {
                    self.apply_mode(&ui_job(op, None, None)?);
                    Ok(())
                }
            });
            if result.is_err() && MODE_ACTIONS.contains(&op.as_str()) {
                // A command may partially succeed; read the actual result once,
                // without issuing another playback-mode command.
                match ui_job("mode_read", None, None) {
                    Ok(reading) => self.apply_mode(&reading),
                    Err(e) => warn!("Mode recovery read: {e}"),
                }
            }
            self.lock().ui_busy = false;
            self.wake();
        }
    }

    /// SMTC cannot identify the active playlist, so this is evidence, not proof.
    fn verify_playlist(&self, before: State, generation: u64) {
        let began = Instant::now();
        while began.elapsed() < Duration::from_secs(5) && generation == self.lock().play_generation {
            let after = HUB.state();
            let changed = !before.playing
                || (&after.title, &after.artist, &after.album) != (&before.title, &before.artist, &before.album)
                || after.elapsed + 2.0 < before.elapsed;
            if after.playing && changed {
                info!(
                    "Playback change observed after playlist activation ({:.0} ms; playlist identity not exposed by SMTC)",
                    began.elapsed().as_secs_f64() * 1000.0
                );
                return;
            }
            thread::sleep(Duration::from_millis(150));
        }
        let mut inner = self.lock();
        if generation == inner.play_generation {
            inner.error = "Playlist: Play sent, but no playback change observed; see plugin.log and uia-worker.log".into();
            warn!("{}", inner.error);
            drop(inner);
            self.wake();
        }
    }

    fn observe_audio(&self, reading: Option<(i64, bool)>) {
        let mut inner = self.lock();
        match reading {
            Some((volume, muted)) => {
                inner.audio_missing_since = None;
                HUB.update(|s| {
                    s.volume = Some(volume);
                    s.muted = Some(muted);
                });
            }
            None => {
                let since = *inner.audio_missing_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= AUDIO_GRACE {
                    HUB.update(|s| {
                        s.volume = None;
                        s.muted = None;
                    });
                }
            }
        }
    }

    /// One thread owns Core Audio: it runs volume commands and, between them,
    /// polls the current level about twice per second.
    fn audio_worker(self: Arc<Self>, rx: Receiver<Job>) {
        let mut audio = Audio::load();
        loop {
            match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(job) => {
                    let _ = self.run_job(job, &mut |op, value| {
                        let op = match op {
                            "volume" => "set",
                            "delta" => "delta",
                            "mute" => "mute",
                            _ => return audio.run("diagnostic", None).map(|_| ()),
                        };
                        let amount = if op == "mute" { None } else { Some(number(value).ok_or("Invalid numeric input")?) };
                        match audio.run(op, amount)? {
                            (Some(volume), Some(muted)) => {
                                self.observe_audio(Some((volume, muted)));
                                Ok(())
                            }
                            _ => Err("Apple Music audio session unavailable; start playback first; see audio-diagnostic.json".into()),
                        }
                    });
                }
                Err(RecvTimeoutError::Timeout) => {
                    match audio.run("read", None) {
                        Ok((Some(volume), Some(muted))) => self.observe_audio(Some((volume, muted))),
                        Ok(_) => self.observe_audio(None),
                        Err(e) => {
                            self.observe_audio(None);
                            warn!("Audio: {e}");
                        }
                    }
                    self.wake();
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    /// Background shuffle/repeat synchronisation while no UI command is pending.
    fn mode_loop(&self) {
        let interval = self.cfg.mode_interval;
        loop {
            let idle = |inner: &Inner| !inner.ui_busy && inner.ui_queued == 0;
            let (due, generation) = {
                let inner = self.lock();
                (HUB.state().connected && (!inner.mode_initialised || interval > 0.0) && idle(&inner), inner.mode_generation)
            };
            if due {
                self.mode_cancel.store(false, Ordering::SeqCst);
                // An explicit command may have arrived between the check and the reset.
                if generation == self.lock().mode_generation {
                    if let Ok(result) = ui_job("mode_read", None, Some(&self.mode_cancel)) {
                        let current = {
                            let inner = self.lock();
                            generation == inner.mode_generation && idle(&inner)
                        };
                        if current && HUB.state().connected {
                            self.apply_mode(&result);
                            self.wake();
                        }
                    }
                }
            }
            thread::sleep(Duration::from_secs_f64(if interval > 0.0 { interval.max(2.0) } else { 12.0 }));
        }
    }

    // ----------------------------------------------------------- outbound

    fn publish(&self, p: &mut Publisher) {
        let (s, art) = HUB.read();
        let now = Instant::now();
        let valid = s.duration > 0.0;
        let key = (s.connected, s.title.clone(), s.artist.clone(), s.album.clone(), s.playing, fmt_time(s.duration));
        let forced = {
            let mut inner = self.lock();
            let forced = inner.timeline_force_at.is_some_and(|at| now >= at);
            if forced {
                inner.timeline_force_at = None;
            }
            forced
        };
        let interval = self.cfg.timeline_interval;
        let timeline = p.timeline_key.as_ref() != Some(&key)
            || forced
            || p.timeline_at.is_none_or(|at| interval > 0.0 && (now - at).as_secs_f64() >= interval);
        if timeline {
            p.timeline_key = Some(key);
            p.timeline_at = Some(now);
        }
        if p.art_id != s.art_id {
            p.art_id = s.art_id.clone();
            p.art = b64(&art);
        }
        let flag = |b: bool| b.to_string();
        let mode_icon = match s.mode.as_str() {
            "Normal" => Some("normal"),
            "Repeat" => Some("repeat"),
            "Repeat One" => Some("repeat_one"),
            "Shuffle" => Some("shuffle"),
            "Shuffle + Repeat All" => Some("shuffle_repeat"),
            "Shuffle + Repeat One" => Some("shuffle_repeat_one"),
            _ => None,
        };
        // Icons keep their last confirmed image through unknown readings.
        if let Some(kind) = mode_icon {
            p.mode_icon = b64(icon(kind));
        }
        if let Some(repeat) = s.repeat_mode {
            p.repeat_icon = b64(icon(match repeat {
                "All" => "repeat",
                "One" => "repeat_one",
                _ => "repeat_off",
            }));
        }
        if let Some(shuffle) = s.shuffle {
            p.shuffle_icon = b64(icon(if shuffle { "shuffle" } else { "shuffle_off" }));
        }
        let (choices, error) = {
            let inner = self.lock();
            (inner.choices.len(), inner.error.clone())
        };
        let unknown = || "--:--".to_string();
        let now_playing = [s.artist.as_str(), s.title.as_str()].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" \u{2014} ");
        let values: Vec<(&str, String)> = vec![
            ("title", s.title.clone()),
            ("artist", s.artist.clone()),
            ("album", s.album.clone()),
            ("status", s.status.clone()),
            ("playing", flag(s.playing)),
            ("elapsed", if s.connected { fmt_time(s.elapsed) } else { unknown() }),
            ("remaining", if valid { fmt_time(s.duration - s.elapsed) } else { unknown() }),
            ("duration", if valid { fmt_time(s.duration) } else { unknown() }),
            ("progress", if valid { format!("{:.0}", (s.elapsed / s.duration * 100.0).clamp(0.0, 100.0)) } else { "0".into() }),
            ("volume", s.volume.map(|v| v.to_string()).unwrap_or_else(|| "Unavailable".into())),
            ("muted", s.muted.map(flag).unwrap_or_else(|| "Unavailable".into())),
            ("artwork", p.art.clone()),
            ("play_icon", b64(icon(if s.playing { "pause" } else if s.connected { "play" } else { "off" }))),
            ("now_playing", now_playing),
            ("error", error),
            ("playlist_count", choices.to_string()),
            ("overlay_url", format!("http://127.0.0.1:{}/overlay", self.cfg.overlay_port)),
            ("connected", flag(s.connected)),
            ("repeat_icon", p.repeat_icon.clone()),
            ("shuffle_icon", p.shuffle_icon.clone()),
            ("mode", s.mode.clone()),
            ("shuffle", s.shuffle.map(flag).unwrap_or_else(|| "Unknown".into())),
            ("repeat_mode", s.repeat_mode.unwrap_or("Unknown").to_string()),
            ("mode_icon", p.mode_icon.clone()),
        ];
        let mut changed = Vec::new();
        for (k, v) in values {
            if TIMELINE_STATES.contains(&k) && !timeline && p.sent.contains_key(k) {
                continue;
            }
            if p.sent.get(k) != Some(&v) {
                self.send(&json!({"type": "stateUpdate", "id": format!("{ID}.state.{k}"), "value": v}));
                p.sent.insert(k, v);
                changed.push(k);
            }
        }
        if !changed.is_empty() {
            info!("TP state updates: {}", changed.join(", "));
        }
        self.publish_connectors(&s, timeline);
    }

    fn publish_connectors(&self, s: &State, timeline: bool) {
        let now = Instant::now();
        let mut updates = Vec::new();
        {
            let mut inner = self.lock();
            for (cid, target, kind) in CONNECTORS {
                let Some(short) = inner.connector_ids.get(cid).cloned() else { continue };
                if inner.pending.contains_key(target) || inner.connector_hold.get(target).is_some_and(|until| now < *until) {
                    continue;
                }
                let value = if target == "volume" {
                    s.volume.map(|v| v as f64)
                } else if s.connected && s.duration > 0.0 {
                    Some((s.elapsed / s.duration * 100.0).clamp(0.0, 100.0))
                } else {
                    None
                };
                let Some(value) = value else { continue };
                if target == "seek" && !timeline && inner.connector_sent.contains_key(cid) {
                    continue;
                }
                // Integer percent is sufficient for passive track-position feedback.
                let value = if kind == "dial" && target == "volume" { (value * 100.0).round() / 100.0 } else { value.round() };
                if inner.connector_sent.get(cid) == Some(&value) {
                    continue;
                }
                let mut msg = json!({"type": "connectorUpdate", "value": value.round() as i64});
                match short {
                    Some(short) => msg["shortId"] = json!(short),
                    None => msg["connectorId"] = json!(format!("pc_{ID}_{cid}")),
                }
                if kind == "dial" {
                    msg["valueDecimal"] = json!(value);
                }
                inner.connector_sent.insert(cid.to_string(), value);
                updates.push((cid, msg));
            }
        }
        for (cid, msg) in updates {
            self.send(&msg);
            info!("TP connector update: {cid}");
        }
    }

    fn session(self: &Arc<Self>) -> R<()> {
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, self.cfg.tp_port));
        let stream = TcpStream::connect_timeout(&address, Duration::from_secs(5)).es()?;
        let _ = stream.set_nodelay(true);
        let mut reader = BufReader::new(stream.try_clone().es()?);
        (&stream).write_all(format!("{}\n", json!({"type": "pair", "id": ID})).as_bytes()).es()?;
        stream.set_read_timeout(Some(Duration::from_secs(10))).es()?;
        let mut first = String::new();
        reader.read_line(&mut first).es()?;
        let hello = serde_json::from_str::<Value>(&first).unwrap_or(Value::Null);
        if hello.get("type").and_then(Value::as_str) != Some("info") {
            return Err("Touch Portal pairing failed".into());
        }
        apply_settings(hello.get("settings"));
        stream.set_read_timeout(None).es()?;
        info!("Paired with Touch Portal");
        let known = {
            let mut inner = self.lock();
            inner.writer = Some(stream.try_clone().es()?);
            inner.connector_sent.clear();
            inner.connector_ids.clear();
            inner.choices_published = false;
            inner.choices.clone()
        };
        let done = Arc::new(AtomicBool::new(false));
        let (portal, finished) = (self.clone(), done.clone());
        thread::spawn(move || {
            let mut line = String::new();
            loop {
                line.clear();
                // Lines are capped so a misbehaving peer cannot exhaust memory.
                match (&mut reader).take(1 << 20).read_line(&mut line) {
                    Ok(n) if n > 0 => {}
                    _ => break,
                }
                if let Ok(msg) = serde_json::from_str::<Value>(&line) {
                    portal.receive(&msg);
                }
                if portal.stop.load(Ordering::SeqCst) {
                    break;
                }
            }
            finished.store(true, Ordering::SeqCst);
            portal.wake();
        });
        if known.is_empty() {
            self.enqueue("refresh", None);
        } else {
            self.send(&json!({"type": "choiceUpdate", "id": format!("{ID}.data.playlist"), "value": known}));
            self.lock().choices_published = true;
        }
        let mut publisher = Publisher::new();
        while !done.load(Ordering::SeqCst) {
            self.publish(&mut publisher);
            self.wait_wake(Duration::from_millis(200));
        }
        self.lock().writer = None;
        let _ = stream.shutdown(Shutdown::Both);
        if self.stop.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err("Touch Portal closed socket".into())
        }
    }

    /// Stay connected to Touch Portal until it asks the plugin to close.
    pub fn run(self: &Arc<Self>) {
        while !self.stop.load(Ordering::SeqCst) {
            if let Err(e) = self.session() {
                warn!("Touch Portal: {e}");
            }
            self.lock().writer = None;
            if !self.stop.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_secs(2));
            }
        }
    }
}

/// Per-connection publishing state: what Touch Portal has already been sent.
struct Publisher {
    sent: HashMap<&'static str, String>,
    timeline_key: Option<(bool, String, String, String, bool, String)>,
    timeline_at: Option<Instant>,
    art_id: String,
    art: String,
    mode_icon: String,
    repeat_icon: String,
    shuffle_icon: String,
}

impl Publisher {
    fn new() -> Self {
        let off = b64(icon("off"));
        Publisher {
            sent: HashMap::new(),
            timeline_key: None,
            timeline_at: None,
            art_id: String::new(),
            art: String::new(),
            mode_icon: off.clone(),
            repeat_icon: off.clone(),
            shuffle_icon: off,
        }
    }
}
