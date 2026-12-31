//! Pure matching logic: playlist/header/button names, repeat and shuffle labels,
//! Apple Music audio-session identity. No I/O, so it is unit-tested below.
#![cfg_attr(not(windows), allow(dead_code))]

pub type Meta = (String, String, String); // (name, automation id, control type name)

pub fn normalized(text: &str) -> String {
    let t: String = text
        .chars()
        .map(|c| match c {
            '\u{201C}' | '\u{201D}' => '"',
            '\u{2018}' | '\u{2019}' => '\'',
            c => c,
        })
        .collect();
    t.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

pub fn token(text: &str) -> String {
    normalized(text).chars().filter(|c| c.is_alphanumeric()).collect()
}

fn has(hay: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| hay.contains(n))
}

pub fn header_matches(text: &str, name: &str) -> bool {
    let nn = normalized(name);
    if text.lines().filter(|l| !l.trim().is_empty()).any(|l| normalized(l) == nn) {
        return !nn.is_empty();
    }
    let t = normalized(text);
    if nn.is_empty() {
        return false;
    }
    if t == nn {
        return true;
    }
    let Some(suffix) = t.strip_prefix(nn.as_str()) else { return false };
    if [",", ":", " \u{2022}", " \u{b7}", " -", " \u{2014}", " \u{2013}", " |", "("].iter().any(|p| suffix.starts_with(p)) {
        return true;
    }
    // "<name> 12 songs" style counts.
    let rest = suffix.trim_start();
    if rest.len() == suffix.len() || !rest.starts_with(|c: char| c.is_ascii_digit()) {
        return false;
    }
    let rest = rest.trim_start_matches(|c: char| c.is_ascii_digit() || c == ',' || c == '.');
    let word = rest.trim_start();
    if word.len() == rest.len() {
        return false;
    }
    ["song", "track", "item"].iter().any(|w| {
        word.strip_prefix(w).is_some_and(|after| {
            let after = after.strip_prefix('s').unwrap_or(after);
            !after.starts_with(|c: char| c.is_alphanumeric() || c == '_')
        })
    })
}

pub fn play_button_score(name: &str, aid: &str, playlist: &str, scoped: bool) -> i32 {
    let (n, a, p) = (normalized(name), token(aid), normalized(playlist));
    if p.is_empty() || has(&n, &["play next", "play later", "play queue", "playback", "shuffle", "pause", "resume"]) {
        return 0;
    }
    if n == format!("play {p}") || n == format!("play \"{p}\"") || n == format!("play '{p}'") {
        return 100;
    }
    if !scoped {
        return 0;
    }
    if n == "play" && !has(&a, &["playpause", "transport", "trackplay", "rowplay", "miniplayer"]) {
        return 70;
    }
    if PLAY_IDS.contains(&a.as_str()) && ["", "play all", "play"].contains(&n.as_str()) {
        return 80;
    }
    if n == "play all" {
        return 60;
    }
    0
}

pub const PLAY_IDS: [&str; 4] = ["playlistplaybutton", "headerplaybutton", "playplaylistbutton", "playallbutton"];

pub const MODE_ACTIONS: [&str; 7] =
    ["mode_cycle", "mode_normal", "mode_repeat", "mode_shuffle", "mode_repeat_one", "mode_shuffle_toggle", "mode_repeat_off"];

pub fn mode_label(shuffle: Option<bool>, repeat: Option<&str>) -> String {
    let (Some(shuffle), Some(repeat)) = (shuffle, repeat) else { return "Unknown".into() };
    if shuffle && repeat != "Off" {
        return format!("Shuffle + Repeat {repeat}");
    }
    if shuffle {
        return "Shuffle".into();
    }
    match repeat {
        "Off" => "Normal",
        "All" => "Repeat",
        "One" => "Repeat One",
        _ => "Unknown",
    }
    .into()
}

pub fn mode_target(op: &str, shuffle: Option<bool>, repeat: Option<&'static str>) -> Result<(bool, &'static str), String> {
    if !MODE_ACTIONS.contains(&op) {
        return Err("Invalid mode action".into());
    }
    let (Some(shuffle), Some(repeat)) = (shuffle, repeat) else {
        return Err("Cannot determine current shuffle/repeat state".into());
    };
    Ok(match op {
        "mode_normal" => (false, "Off"), // legacy reset of both modes
        "mode_cycle" => (shuffle, match repeat {
            "Off" => "All",
            "All" => "One",
            _ => "Off",
        }),
        "mode_shuffle_toggle" => (!shuffle, repeat),
        "mode_shuffle" => (true, repeat),
        "mode_repeat_off" => (shuffle, "Off"),
        "mode_repeat" => (shuffle, "All"),
        _ => (shuffle, "One"),
    })
}

fn mode_text(text: &str) -> String {
    let n: String = normalized(text)
        .chars()
        .map(|c| if "()[]:,;\u{2013}\u{2014}/".contains(c) { ' ' } else { c })
        .collect();
    let n = n.split_whitespace().collect::<Vec<_>>().join(" ");
    let n = n.strip_suffix(" toggle button").or_else(|| n.strip_suffix(" button")).unwrap_or(&n);
    n.trim_end().to_string()
}

/// Accessible names can describe the current state OR the next action.
/// Only explicit state words are interpreted, never a bare Shuffle label.
pub fn parse_shuffle(text: &str) -> Option<bool> {
    let n = mode_text(text);
    for verb in ["turn ", "switch ", "set "] {
        if let Some(rest) = n.strip_prefix(verb) {
            match rest {
                "shuffle off" | "off shuffle" => return Some(true),
                "shuffle on" | "on shuffle" => return Some(false),
                _ => {}
            }
        }
    }
    match n.as_str() {
        "enable shuffle" => return Some(false),
        "disable shuffle" => return Some(true),
        "shuffling" | "shuffle mode on" => return Some(true),
        "not shuffling" | "shuffle mode off" => return Some(false),
        _ => {}
    }
    let rest = n.strip_prefix("shuffle")?;
    let rest = rest.strip_prefix(" songs").unwrap_or(rest);
    let rest = rest
        .strip_prefix(" is currently")
        .or_else(|| rest.strip_prefix(" is"))
        .or_else(|| rest.strip_prefix(" currently"))
        .unwrap_or(rest);
    let rest = rest.strip_prefix(" turned").unwrap_or(rest);
    match rest.strip_prefix(' ')? {
        "on" | "enabled" | "selected" | "checked" | "active" => Some(true),
        "off" | "disabled" | "not selected" | "unchecked" | "inactive" => Some(false),
        _ => None,
    }
}

pub fn parse_repeat(text: &str) -> Option<&'static str> {
    let n = mode_text(text);
    match n.as_str() {
        "turn repeat on" | "turn on repeat" | "enable repeat" => return Some("Off"),
        // Turning repeat off could describe either repeat-all or repeat-one.
        "turn repeat off" | "turn off repeat" | "disable repeat" => return None,
        // Apple Music's actual RepeatButton accessible name when disabled.
        "no repeat" | "not repeating" | "do not repeat" | "don't repeat" => return Some("Off"),
        _ => {}
    }
    // "repeat mode is currently set to all" -> "repeat all"
    fn strip_fillers<'a>(rest: &'a str, fillers: &[&str]) -> Option<&'a str> {
        if let Some((first, others)) = fillers.split_first() {
            if let Some(after) = rest.strip_prefix(first) {
                if let Some(found) = strip_fillers(after, others) {
                    return Some(found);
                }
            }
            return strip_fillers(rest, others);
        }
        rest.strip_prefix(' ')
    }
    let n = match n.strip_prefix("repeat").and_then(|r| strip_fillers(r, &[" mode", " is", " currently", " set to"])) {
        Some(tail) => format!("repeat {tail}"),
        None => n,
    };
    match n.as_str() {
        "repeat off" | "repeat disabled" | "repeat none" | "repeat not selected" | "repeat inactive" => Some("Off"),
        "repeat all" | "repeat all songs" | "repeat all tracks" | "repeat playlist" | "repeat album" | "repeat on"
        | "repeat enabled" => Some("All"),
        "repeat one" | "repeat 1" | "repeat song" | "repeat track" | "repeat one song" | "repeat current song"
        | "repeat current track" | "repeat single song" | "repeat single track" | "repeat 1 song" | "repeat 1 track"
        | "repeat one track" => Some("One"),
        _ => None,
    }
}

pub fn parses_mode(kind: &str, text: &str) -> bool {
    if kind == "shuffle" {
        parse_shuffle(text).is_some()
    } else {
        parse_repeat(text).is_some()
    }
}

pub const MODE_CONTROL_TYPES: [&str; 5] =
    ["ButtonControl", "CheckBoxControl", "RadioButtonControl", "ToggleButtonControl", "CustomControl"];

/// Score a control as the transport shuffle/repeat button. Zero means "not it".
pub fn mode_candidate(kind: &str, name: &str, aid: &str, typ: &str, anc: &[Meta]) -> i32 {
    if !MODE_CONTROL_TYPES.contains(&typ) {
        return 0;
    }
    let (n, a) = (normalized(name), token(aid));
    let ancestors = anc.iter().map(|(x, y, _)| format!("{} {}", token(x), token(y))).collect::<Vec<_>>().join(" ");
    // Do not select playlist/album Shuffle actions or row/context menus.
    if has(&a, &["playlist", "header", "album", "row", "context", "menu"]) {
        return 0;
    }
    if has(&ancestors, &["playlistheader", "albumheader", "contextmenu", "trackrow"]) {
        return 0;
    }
    if has(&n, &["shuffle playlist", "shuffle all", "shuffle play", "shuffle album", "play shuffled"]) {
        return 0;
    }
    let scoped = has(
        &ancestors,
        &["transport", "nowplaying", "miniplayer", "playbackcontrols", "playercontrols", "playerbar", "playbackbar", "playbackcontrol", "musicplayer"],
    );
    let bonus = if scoped { 20 } else { 0 };
    let exact = [
        format!("{kind}button"),
        format!("{kind}togglebutton"),
        format!("{kind}modebutton"),
        format!("playback{kind}button"),
        format!("transport{kind}button"),
        format!("{kind}control"),
        kind.to_string(),
    ];
    if exact.contains(&a) {
        return 100 + bonus;
    }
    if a.contains(kind) && has(&a, &["transport", "player", "playback", "miniplayer", "nowplaying"]) {
        return 95 + bonus;
    }
    if parses_mode(kind, &n) {
        return 80 + bonus;
    }
    if (n == kind || n == format!("{kind} mode")) && scoped {
        return 90;
    }
    if n == kind {
        return 20;
    }
    0
}

/// Decide which UI rows are playlists. Returns (unique label, row index).
pub fn playlist_candidates(rows: &[(Meta, Vec<Meta>)]) -> Vec<(String, usize)> {
    let mut choices: Vec<(String, usize)> = Vec::new();
    let mut seen: Vec<(String, String)> = Vec::new();
    for (index, ((name, aid, kind), ancestors)) in rows.iter().enumerate() {
        let name = name.trim();
        let tok: String = aid.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect();
        if name.is_empty()
            || !["ListItemControl", "TreeItemControl", "DataItemControl", "ButtonControl", "HyperlinkControl", "CustomControl"]
                .contains(&kind.as_str())
        {
            continue;
        }
        let explicit = has(&tok, &["ikindeplaylist", "kindplaylist", "kindeplaylist"]);
        let folder = tok.contains("folder") || kind.to_lowercase().contains("folder");
        // Only trust generic rows inside an identifiable playlist-specific sidebar container.
        let scoped = ancestors.iter().any(|(n, a, k)| {
            let a = a.to_lowercase();
            (a.contains("playlist") && has(&a, &["sidebar", "navigation", "section", "group", "tree"]))
                || (["playlists", "my playlists"].contains(&n.trim().to_lowercase().as_str())
                    && ["GroupControl", "TreeControl", "ListControl", "PaneControl"].contains(&k.as_str()))
        });
        let row_kind = ["ListItemControl", "TreeItemControl", "DataItemControl"].contains(&kind.as_str());
        if folder || !(explicit || (scoped && row_kind)) {
            continue;
        }
        if ["playlists", "new playlist", "create playlist", "show all", "all playlists"].contains(&name.to_lowercase().as_str()) {
            continue;
        }
        if !aid.is_empty() {
            let key = (name.to_string(), aid.clone());
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
        }
        let mut label = name.to_string();
        let mut i = 2;
        while choices.iter().any(|(l, _)| *l == label) {
            label = format!("{name} [{i}]");
            i += 1;
        }
        choices.push((label, index));
    }
    choices
}

pub fn is_apple_id(id: &str) -> bool {
    id.to_lowercase().replace(' ', "").contains("applemusic")
}

/// True only for the Apple Music executable or its Store package identity.
pub fn apple_audio_identity(name: &str, path: &str, identifier: &str) -> bool {
    const SEP: [char; 5] = ['\\', '/', '|', '!', '#'];
    fn package(text: &str) -> bool {
        let t = text.to_lowercase();
        let needle = "appleinc.applemusicwin_";
        let mut from = 0;
        while let Some(pos) = t[from..].find(needle) {
            let start = from + pos;
            let before_ok = start == 0 || t[..start].ends_with(SEP);
            let tail = &t[start + needle.len()..];
            let run = tail.trim_start_matches(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '_');
            if before_ok && run.len() < tail.len() && (run.is_empty() || run.starts_with(SEP)) {
                return true;
            }
            from = start + needle.len();
        }
        false
    }
    fn exe(identifier: &str) -> bool {
        let t = identifier.to_lowercase();
        let needle = "applemusic.exe";
        let mut from = 0;
        while let Some(pos) = t[from..].find(needle) {
            let start = from + pos;
            let before_ok = start == 0 || t[..start].ends_with(['\\', '/']);
            let tail = &t[start + needle.len()..];
            if before_ok && (tail.is_empty() || tail.starts_with(['|', '!', '#'])) {
                return true;
            }
            from = start + needle.len();
        }
        false
    }
    let name = name.to_lowercase();
    name == "applemusic.exe" || name == "apple music.exe" || package(path) || package(identifier) || exe(identifier)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(n: &str, a: &str, k: &str) -> Meta {
        (n.into(), a.into(), k.into())
    }

    #[test]
    fn repeat_labels() {
        assert_eq!(parse_repeat("Do Not Repeat"), Some("Off"));
        assert_eq!(parse_repeat("Repeat All"), Some("All"));
        assert_eq!(parse_repeat("Repeat One"), Some("One"));
        assert_eq!(parse_repeat("Repeat mode is currently set to all button"), Some("All"));
        assert_eq!(parse_repeat("Repeat: Off"), Some("Off"));
        assert_eq!(parse_repeat("Turn repeat off"), None);
        assert_eq!(parse_repeat("Repeat"), None);
        assert_eq!(parse_repeat("Turn on repeat"), Some("Off"));
    }

    #[test]
    fn shuffle_labels() {
        assert_eq!(parse_shuffle("Shuffle"), None);
        assert_eq!(parse_shuffle("Shuffle on"), Some(true));
        assert_eq!(parse_shuffle("Shuffle is currently turned off"), Some(false));
        assert_eq!(parse_shuffle("Turn shuffle off"), Some(true));
        assert_eq!(parse_shuffle("Turn on shuffle"), Some(false));
        assert_eq!(parse_shuffle("Shuffle songs: not selected (toggle button)"), Some(false));
        assert_eq!(parse_shuffle("Shuffle playlist"), None);
    }

    #[test]
    fn mode_targets() {
        assert_eq!(mode_target("mode_cycle", Some(true), Some("Off")), Ok((true, "All")));
        assert_eq!(mode_target("mode_cycle", Some(false), Some("One")), Ok((false, "Off")));
        assert_eq!(mode_target("mode_normal", Some(true), Some("All")), Ok((false, "Off")));
        assert_eq!(mode_target("mode_shuffle_toggle", Some(true), Some("All")), Ok((false, "All")));
        assert!(mode_target("mode_cycle", None, Some("Off")).is_err());
        assert!(mode_target("bogus", Some(true), Some("Off")).is_err());
        assert_eq!(mode_label(Some(true), Some("One")), "Shuffle + Repeat One");
        assert_eq!(mode_label(Some(false), Some("All")), "Repeat");
        assert_eq!(mode_label(None, Some("All")), "Unknown");
    }

    #[test]
    fn mode_candidates() {
        assert_eq!(mode_candidate("repeat", "Do Not Repeat", "RepeatButton", "ButtonControl", &[]), 100);
        let transport = [m("", "TransportControls", "GroupControl")];
        assert_eq!(mode_candidate("shuffle", "Shuffle", "ShuffleButton", "ButtonControl", &transport), 120);
        assert_eq!(mode_candidate("shuffle", "Shuffle", "PlaylistShuffleButton", "ButtonControl", &[]), 0);
        assert_eq!(mode_candidate("shuffle", "Shuffle playlist", "", "ButtonControl", &[]), 0);
        assert_eq!(mode_candidate("shuffle", "Shuffle", "", "TextControl", &[]), 0);
        assert_eq!(mode_candidate("shuffle", "Shuffle", "", "ButtonControl", &[]), 20);
    }

    #[test]
    fn headers_and_play_buttons() {
        assert!(header_matches("Road Trip", "road  trip"));
        assert!(header_matches("Road Trip 12 songs", "Road Trip"));
        assert!(header_matches("Road Trip \u{2022} Updated", "Road Trip"));
        assert!(header_matches("Playlist\nRoad Trip\n12 songs", "Road Trip"));
        assert!(!header_matches("Road Tripping", "Road Trip"));
        assert!(!header_matches("Road Trip 12 songbirds", "Road Trip"));
        assert!(!header_matches("Anything", ""));
        assert_eq!(play_button_score("Play Road Trip", "", "Road Trip", false), 100);
        assert_eq!(play_button_score("Play", "", "Road Trip", false), 0);
        assert_eq!(play_button_score("Play", "", "Road Trip", true), 70);
        assert_eq!(play_button_score("Play", "TransportPlayPause", "Road Trip", true), 0);
        assert_eq!(play_button_score("", "PlaylistPlayButton", "Road Trip", true), 80);
        assert_eq!(play_button_score("Play Next", "", "Road Trip", true), 0);
        assert_eq!(play_button_score("Shuffle", "", "Road Trip", true), 0);
    }

    #[test]
    fn playlist_rows() {
        let sidebar = vec![m("Playlists", "", "GroupControl")];
        let rows = vec![
            (m("Road Trip", "Sidebar.kind_playlist.1", "ListItemControl"), vec![]),
            (m("Road Trip", "Sidebar.kind_playlist.2", "ListItemControl"), vec![]),
            (m("Road Trip", "Sidebar.kind_playlist.1", "ListItemControl"), vec![]),
            (m("Focus", "", "ListItemControl"), sidebar.clone()),
            (m("Some Song", "", "ListItemControl"), vec![m("Songs", "", "ListControl")]),
            (m("New Playlist", "", "ListItemControl"), sidebar.clone()),
            (m("My Folder", "playlist_folder_3", "TreeItemControl"), sidebar.clone()),
            (m("Play", "", "ButtonControl"), sidebar),
        ];
        let got: Vec<String> = playlist_candidates(&rows).into_iter().map(|(l, _)| l).collect();
        assert_eq!(got, ["Road Trip", "Road Trip [2]", "Focus"]);
    }

    #[test]
    fn audio_identity() {
        assert!(apple_audio_identity("AppleMusic.exe", "", ""));
        assert!(apple_audio_identity("", r"C:\Program Files\WindowsApps\AppleInc.AppleMusicWin_1.2.3_x64__nzyj5cx40ttqa\AppleMusic.exe", ""));
        assert!(apple_audio_identity("", "", r"{0.0.0}|\Device\HarddiskVolume3\Apps\AppleMusic.exe|{guid}"));
        assert!(apple_audio_identity("", "", "AppleInc.AppleMusicWin_nzyj5cx40ttqa!App"));
        assert!(!apple_audio_identity("NotAppleMusic.exe", r"C:\Tools\NotAppleMusic.exe", r"C:\Tools\NotAppleMusic.exe|x"));
        assert!(!apple_audio_identity("chrome.exe", r"C:\x\chrome.exe", "fakeAppleInc.AppleMusicWin_1"));
        assert!(!apple_audio_identity("", "", ""));
        assert!(is_apple_id("AppleInc.AppleMusicWin_nzyj5cx40ttqa!App"));
        assert!(!is_apple_id("Spotify.exe"));
    }
}
