//! Windows media session (GSMTC): now-playing data, timeline and transport commands.
//! Only ever selects an Apple Music session, never another application.
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::json;
use windows::core::{Interface, RuntimeType};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session, GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackInfo as PlaybackInfo,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
    GlobalSystemMediaTransportControlsSessionTimelineProperties as Timeline,
};
use windows::Media::MediaPlaybackAutoRepeatMode;
use windows::Storage::Streams::IRandomAccessStream;
use windows_future::{AsyncStatus, IAsyncOperation};

use crate::hub::{apply_mode_observation, HUB};
use crate::icons;
use crate::text::{is_apple_id, mode_label};
use crate::util::{clamp, Es, WinStr, R};
use crate::{info, warn};

const MEDIA_GRACE: Duration = Duration::from_secs(5);
const METADATA_TIMEOUT: Duration = Duration::from_secs(15);

/// Wait for a WinRT operation without blocking forever on an unresponsive app.
pub fn wait<T: RuntimeType + 'static>(op: &IAsyncOperation<T>, timeout: Duration) -> R<T> {
    let deadline = Instant::now() + timeout;
    while op.Status().es()? == AsyncStatus::Started {
        if Instant::now() >= deadline {
            let _ = op.Cancel();
            return Err("timed out".into());
        }
        thread::sleep(Duration::from_millis(5));
    }
    op.GetResults().es()
}

pub fn manager() -> R<Manager> {
    wait(&Manager::RequestAsync().es()?, Duration::from_secs(5))
}

/// Prefer the currently playing Apple session, never another application.
pub fn select_apple_session(manager: &Manager) -> R<Option<Session>> {
    let apple = |s: &Session| s.SourceAppUserModelId().map(|id| is_apple_id(&id.text())).unwrap_or(false);
    let playing =
        |s: &Session| s.GetPlaybackInfo().and_then(|i| i.PlaybackStatus()).map(|st| st == Status::Playing).unwrap_or(false);
    let current = manager.GetCurrentSession().ok().filter(|s| apple(s));
    if let Some(s) = &current {
        if playing(s) {
            return Ok(current);
        }
    }
    let candidates: Vec<Session> = match manager.GetSessions() {
        Ok(list) => list.into_iter().filter(|s| apple(s)).collect(),
        Err(e) => return if current.is_some() { Ok(current) } else { Err(e.to_string()) },
    };
    if let Some(active) = candidates.iter().find(|s| playing(s)) {
        return Ok(Some(active.clone()));
    }
    Ok(current.or_else(|| candidates.into_iter().next()))
}

type Track = (String, String, String);

/// What the timeline thread shares with the metadata thread.
#[derive(Default)]
struct Shared {
    session: Option<Session>,
    epoch: u64,
    track: Option<Track>,
}

#[derive(Default)]
struct Watcher {
    manager: Option<Manager>,
    bound_id: Option<String>,
    missing_since: Option<Instant>,
    session_lost: bool,
    previous: Option<bool>,
    resume: Option<Instant>,
    timeline_duration: f64,
}

fn native_mode_observation(info: &PlaybackInfo) -> Option<serde_json::Value> {
    let shuffle = info.IsShuffleActive().ok()?.Value().ok()?;
    let repeat = match info.AutoRepeatMode().ok()?.Value().ok()? {
        MediaPlaybackAutoRepeatMode::None => "Off",
        MediaPlaybackAutoRepeatMode::Track => "One",
        MediaPlaybackAutoRepeatMode::List => "All",
        _ => return None,
    };
    Some(json!({"mode": mode_label(Some(shuffle), Some(repeat)), "shuffle": shuffle, "repeat_mode": repeat}))
}

impl Watcher {
    fn unavailable(&mut self, shared: &Mutex<Shared>) {
        let now = Instant::now();
        let since = *self.missing_since.get_or_insert(now);
        if now - since < MEDIA_GRACE || self.session_lost {
            return;
        }
        self.session_lost = true;
        self.bound_id = None;
        self.previous = None;
        self.resume = None;
        self.timeline_duration = 0.0;
        {
            let mut sh = shared.lock().unwrap();
            sh.session = None;
            sh.track = None;
            sh.epoch += 1;
        }
        HUB.clear_media();
        info!("Media session unavailable for {:.1}s; retained confirmed mode", MEDIA_GRACE.as_secs_f64());
    }

    fn bind(&mut self, session: &Session, shared: &Mutex<Shared>) {
        let id = session.SourceAppUserModelId().map(|h| h.text()).unwrap_or_default();
        let mut sh = shared.lock().unwrap();
        if self.bound_id.as_deref() == Some(id.as_str()) && sh.session.is_some() {
            sh.session = Some(session.clone());
            return;
        }
        sh.session = Some(session.clone());
        sh.track = None;
        sh.epoch += 1;
        drop(sh);
        self.bound_id = Some(id.clone());
        self.timeline_duration = 0.0;
        self.previous = None;
        self.resume = None;
        info!("Media selected Apple session: {id}");
    }

    fn observe_timeline(&mut self, t: &Timeline, playing: bool) -> R<(f64, f64)> {
        let now = Instant::now();
        if playing && self.previous == Some(false) {
            self.resume = Some(now);
        } else if !playing {
            self.resume = None;
        }
        self.previous = Some(playing);
        let secs = |ticks: i64| ticks as f64 / 1e7;
        let start = secs(t.StartTime().es()?.duration);
        let mut duration = (secs(t.EndTime().es()?.duration) - start).max(0.0);
        let mut elapsed = (secs(t.Position().es()?.duration) - start).max(0.0);
        // A momentarily empty or slightly jittery duration is not a track change.
        if duration > 0.0 && (self.timeline_duration == 0.0 || (duration - self.timeline_duration).abs() > 1.0) {
            self.timeline_duration = duration;
        }
        duration = self.timeline_duration;
        if playing && duration > 0.0 {
            if let (Ok(updated), Ok(unix)) = (t.LastUpdatedTime(), SystemTime::now().duration_since(UNIX_EPOCH)) {
                // DateTime counts 100 ns ticks from 1601-01-01 UTC.
                let now_ticks = unix.as_nanos() as i64 / 100 + 116_444_736_000_000_000;
                let age = secs(now_ticks - updated.universal_time);
                if (0.0..=86400.0).contains(&age) {
                    elapsed += match self.resume {
                        Some(resume) => age.min((now - resume).as_secs_f64()),
                        None => age,
                    };
                }
            }
        }
        if duration > 0.0 {
            elapsed = elapsed.min(duration);
        }
        Ok((elapsed, duration))
    }

    fn poll(&mut self, shared: &Mutex<Shared>) -> R<()> {
        if self.manager.is_none() {
            self.manager = Some(manager()?);
        }
        let Some(session) = select_apple_session(self.manager.as_ref().unwrap())? else {
            self.unavailable(shared);
            return Ok(());
        };
        self.bind(&session, shared);
        // Cheap, synchronous transport and timeline properties only. Slow
        // metadata and artwork requests run on their own thread.
        let info = session.GetPlaybackInfo().es()?;
        let timeline = session.GetTimelineProperties().es()?;
        let status = info.PlaybackStatus().es()?;
        let playing = status == Status::Playing;
        let (elapsed, duration) = self.observe_timeline(&timeline, playing)?;
        if self.session_lost {
            info!("Media session recovered");
        }
        self.missing_since = None;
        self.session_lost = false;
        // Only bootstrap from explicitly provided Windows values. Never let a
        // potentially stale Windows mode overwrite a UI-confirmed mode.
        if HUB.state().mode == "Unknown" {
            if let Some(observed) = native_mode_observation(&info) {
                apply_mode_observation(&observed);
            }
        }
        let status = match status {
            Status::Closed => "Closed",
            Status::Opened => "Opened",
            Status::Changing => "Changing",
            Status::Stopped => "Stopped",
            Status::Playing => "Playing",
            Status::Paused => "Paused",
            _ => "Unknown",
        };
        HUB.update(|s| {
            s.connected = true;
            s.playing = playing;
            s.status = status.into();
            s.elapsed = elapsed;
            s.duration = duration;
        });
        Ok(())
    }
}

fn read_artwork(stream_ref: &windows::Storage::Streams::IRandomAccessStreamReference) -> R<Vec<u8>> {
    let stream = wait(&stream_ref.OpenReadAsync().es()?, Duration::from_secs(4)).map_err(|e| format!("artwork open: {e}"))?;
    let stream: IRandomAccessStream = stream.cast().es()?;
    let size = stream.Size().es()?;
    if size == 0 || size > 16 * 1024 * 1024 {
        return Err(format!("artwork read: unusable size {size}"));
    }
    icons::encode_art(&stream).map_err(|e| format!("artwork decode: {e}"))
}

fn metadata_loop(shared: Arc<Mutex<Shared>>) {
    let mut have_art = false;
    let mut art_next = Instant::now();
    let mut seen_epoch = 0;
    let mut empty_logged = false;
    loop {
        thread::sleep(Duration::from_millis(1000));
        let (session, epoch) = {
            let sh = shared.lock().unwrap();
            (sh.session.clone(), sh.epoch)
        };
        if epoch != seen_epoch {
            seen_epoch = epoch;
            have_art = false;
            art_next = Instant::now();
            empty_logged = false;
        }
        let Some(session) = session else { continue };
        let props = match session.TryGetMediaPropertiesAsync().es().and_then(|op| wait(&op, METADATA_TIMEOUT)) {
            Ok(p) => p,
            Err(e) => {
                warn!("Media media properties: {e}");
                continue;
            }
        };
        let title = props.Title().map(|t| t.text()).unwrap_or_default();
        if title.is_empty() {
            if !empty_logged {
                warn!("Media selected Apple session returned no track title; retaining confirmed metadata");
                empty_logged = true;
            }
            continue;
        }
        empty_logged = false;
        let mut artist = props.Artist().map(|t| t.text()).unwrap_or_default();
        let mut album = props.AlbumTitle().map(|t| t.text()).unwrap_or_default();
        if let Some((a, b)) = artist.clone().split_once(" \u{2014} ") {
            if album.is_empty() || album == b {
                artist = a.to_string();
                album = b.to_string();
            }
        }
        let key: Track = (title.clone(), artist.clone(), album.clone());
        let thumbnail = props.Thumbnail().ok();
        {
            let mut sh = shared.lock().unwrap();
            if sh.epoch != epoch {
                continue;
            }
            if sh.track.as_ref() != Some(&key) {
                sh.track = Some(key.clone());
                have_art = false;
                art_next = Instant::now();
                HUB.update(|s| {
                    s.title = title;
                    s.artist = artist;
                    s.album = album;
                });
                // A confirmed new track without a thumbnail must not keep an unrelated cover.
                if thumbnail.is_none() {
                    HUB.set_art(icons::icon("art").to_vec());
                }
                info!("Media track metadata changed");
            }
        }
        if let Some(thumbnail) = thumbnail {
            if !have_art && Instant::now() >= art_next {
                match read_artwork(&thumbnail) {
                    Ok(art) => {
                        let sh = shared.lock().unwrap();
                        if sh.epoch == epoch && sh.track.as_ref() == Some(&key) {
                            HUB.set_art(art);
                            have_art = true;
                        }
                    }
                    Err(e) => warn!("Media {e}"),
                }
                art_next = Instant::now() + Duration::from_secs(2);
            }
        }
    }
}

pub fn start() {
    let shared = Arc::new(Mutex::new(Shared::default()));
    let for_metadata = shared.clone();
    thread::spawn(move || {
        crate::com_init();
        metadata_loop(for_metadata);
    });
    thread::spawn(move || {
        crate::com_init();
        let mut watcher = Watcher::default();
        loop {
            if let Err(e) = watcher.poll(&shared) {
                warn!("Media transport error: {e}");
                watcher.manager = None;
            }
            thread::sleep(Duration::from_millis(250));
        }
    });
}

/// Transport commands, run on the command worker thread.
#[derive(Default)]
pub struct Commands {
    manager: Option<Manager>,
}

impl Commands {
    fn session(&mut self) -> R<Session> {
        if self.manager.is_none() {
            self.manager = Some(manager()?);
        }
        select_apple_session(self.manager.as_ref().unwrap())?.ok_or_else(|| "Play a track in Apple Music first".to_string())
    }

    pub fn command(&mut self, op: &str) -> R<()> {
        let s = self.session()?;
        let operation = match op {
            "toggle" => s.TryTogglePlayPauseAsync(),
            "play" => s.TryPlayAsync(),
            "pause" => s.TryPauseAsync(),
            "next" => s.TrySkipNextAsync(),
            "previous" => s.TrySkipPreviousAsync(),
            _ => return Err(format!("Unknown command {op}")),
        }
        .es()?;
        if !wait(&operation, Duration::from_secs(5))? {
            return Err(format!("Apple Music rejected {op}"));
        }
        Ok(())
    }

    pub fn seek(&mut self, percent: f64) -> R<()> {
        let s = self.session()?;
        if !s.GetPlaybackInfo().and_then(|i| i.Controls()).and_then(|c| c.IsPlaybackPositionEnabled()).es()? {
            return Err("Apple Music does not expose seeking for this track".into());
        }
        let t = s.GetTimelineProperties().es()?;
        let (start, end) = (t.StartTime().es()?.duration, t.EndTime().es()?.duration);
        if end <= start {
            return Err("Track duration unavailable".into());
        }
        let position = start + ((end - start) as f64 * clamp(percent, 0.0, 100.0)? / 100.0).round() as i64;
        if !wait(&s.TryChangePlaybackPositionAsync(position).es()?, Duration::from_millis(1500))? {
            return Err("Apple Music rejected seek".into());
        }
        Ok(())
    }
}
