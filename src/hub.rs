//! Current player state shared by the media, audio, Touch Portal and overlay threads.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};

use serde_json::{json, Value};

use crate::text::mode_label;
use crate::util::{content_id, root, write_atomic};

#[derive(Clone)]
pub struct State {
    pub connected: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub playing: bool,
    pub status: String,
    pub elapsed: f64,
    pub duration: f64,
    pub volume: Option<i64>,
    pub muted: Option<bool>,
    pub art_id: String,
    pub mode: String,
    pub shuffle: Option<bool>,
    pub repeat_mode: Option<&'static str>,
    pub overlay: bool,
}

impl State {
    fn empty() -> Self {
        State {
            connected: false,
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            playing: false,
            status: "No Apple Music session".into(),
            elapsed: 0.0,
            duration: 0.0,
            volume: None,
            muted: None,
            art_id: "placeholder".into(),
            mode: "Unknown".into(),
            shuffle: None,
            repeat_mode: None,
            overlay: true,
        }
    }
    pub fn to_json(&self) -> Value {
        json!({
            "connected": self.connected, "title": self.title, "artist": self.artist, "album": self.album,
            "playing": self.playing, "status": self.status, "elapsed": self.elapsed, "duration": self.duration,
            "volume": self.volume, "muted": self.muted, "art_id": self.art_id, "mode": self.mode,
            "shuffle": self.shuffle, "repeat_mode": self.repeat_mode, "overlay": self.overlay,
        })
    }
}

pub struct Hub {
    inner: Mutex<(State, Vec<u8>)>,
}

pub static HUB: LazyLock<Hub> =
    LazyLock::new(|| Hub { inner: Mutex::new((State::empty(), crate::icons::icon("art").to_vec())) });

/// Whether the current artwork is also saved as artwork.png (off by default).
static ART_FILE: AtomicBool = AtomicBool::new(false);
static ART_WRITE: Mutex<()> = Mutex::new(());

pub fn art_file() -> std::path::PathBuf {
    root().join("artwork.png")
}

impl Hub {
    pub fn update(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.inner.lock().unwrap().0);
    }
    pub fn set_art(&self, art: Vec<u8>) {
        {
            let mut guard = self.inner.lock().unwrap();
            let id = content_id(&art);
            if guard.0.art_id == id {
                return;
            }
            guard.0.art_id = id;
            guard.1 = art;
        }
        if ART_FILE.load(Ordering::SeqCst) {
            self.write_art_file();
        }
    }
    fn write_art_file(&self) {
        let _serial = ART_WRITE.lock().unwrap();
        let art = self.inner.lock().unwrap().1.clone();
        let path = art_file();
        let tmp = root().join("artwork.png.tmp");
        // Replace in one step so a reader never sees a half-written image; fall
        // back to writing in place if another program holds the file open.
        let result = std::fs::write(&tmp, &art).and_then(|_| std::fs::rename(&tmp, &path)).or_else(|_| {
            let _ = std::fs::remove_file(&tmp);
            std::fs::write(&path, &art)
        });
        if let Err(e) = result {
            crate::warn!("Could not write {}: {e}", path.display());
        }
    }
    /// Turn the artwork file on or off. Returns true when the setting changed.
    pub fn save_art_file(&self, enabled: bool) -> bool {
        if ART_FILE.swap(enabled, Ordering::SeqCst) == enabled {
            return false;
        }
        if enabled {
            self.write_art_file();
        } else {
            let _serial = ART_WRITE.lock().unwrap();
            let _ = std::fs::remove_file(art_file());
        }
        true
    }
    pub fn state(&self) -> State {
        self.inner.lock().unwrap().0.clone()
    }
    pub fn read(&self) -> (State, Vec<u8>) {
        self.inner.lock().unwrap().clone()
    }
    /// Media session gone: clear track data but keep the playback mode and volume,
    /// which belong to the application rather than its transient media session.
    pub fn clear_media(&self) {
        {
            let mut guard = self.inner.lock().unwrap();
            let fresh = State::empty();
            let s = &mut guard.0;
            s.connected = fresh.connected;
            s.title = fresh.title;
            s.artist = fresh.artist;
            s.album = fresh.album;
            s.playing = fresh.playing;
            s.status = fresh.status;
            s.elapsed = fresh.elapsed;
            s.duration = fresh.duration;
        }
        self.set_art(crate::icons::icon("art").to_vec());
    }
    pub fn visible(&self, mode: &str) {
        let mut guard = self.inner.lock().unwrap();
        guard.0.overlay = if mode == "toggle" { !guard.0.overlay } else { mode == "show" };
    }
}

fn repeat_name(value: Option<&str>) -> Option<&'static str> {
    match value {
        Some("Off") => Some("Off"),
        Some("All") => Some("All"),
        Some("One") => Some("One"),
        _ => None,
    }
}

fn mode_cache() -> std::path::PathBuf {
    root().join("last-mode.json")
}

/// Accept only a complete, self-consistent reading. A temporarily hidden or
/// unavailable accessibility control is not a mode change.
pub fn apply_mode_observation(result: &Value) -> bool {
    let Some(shuffle) = result.get("shuffle").and_then(Value::as_bool) else { return false };
    let Some(repeat) = repeat_name(result.get("repeat_mode").and_then(Value::as_str)) else { return false };
    let label = mode_label(Some(shuffle), Some(repeat));
    if result.get("mode").and_then(Value::as_str) != Some(label.as_str()) || label == "Unknown" {
        return false;
    }
    HUB.update(|s| {
        s.mode = label.clone();
        s.shuffle = Some(shuffle);
        s.repeat_mode = Some(repeat);
    });
    let record = json!({"mode": label, "shuffle": shuffle, "repeat_mode": repeat});
    let stored = std::fs::read_to_string(mode_cache()).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
    if stored.as_ref() != Some(&record) && write_atomic(&mode_cache(), &record.to_string()).is_err() {
        crate::warn!("Could not save last confirmed playback mode");
    }
    true
}

pub fn restore_cached_mode() -> bool {
    std::fs::read_to_string(mode_cache())
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .is_some_and(|v| apply_mode_observation(&v))
}
