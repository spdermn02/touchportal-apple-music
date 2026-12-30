//! Apple Music window control through Windows UI Automation: playlist
//! discovery and playback, shuffle and repeat. Runs in a short-lived child
//! process (`--uia <op>`) so a hung accessibility call cannot stall playback.
//! Uses accessibility patterns only: no mouse movement, no key presses.
use std::collections::HashMap;
use std::thread::sleep;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::*;

use crate::text::*;
use crate::util::{is_apple_process, root, write_atomic, Es, WinStr, R};
use crate::{info, warn};

type El = IUIAutomationElement;

const BUTTON: i32 = 50000;
const CHECKBOX: i32 = 50002;
const HYPERLINK: i32 = 50005;
const LIST_ITEM: i32 = 50007;
const LIST: i32 = 50008;
const RADIO: i32 = 50013;
const TEXT: i32 = 50020;
const TREE_ITEM: i32 = 50024;
const CUSTOM: i32 = 50025;
const GROUP: i32 = 50026;
const DATA_ITEM: i32 = 50029;
const PANE: i32 = 50033;
const HEADER: i32 = 50034;

fn type_name(id: i32) -> String {
    const NAMES: [&str; 41] = [
        "Button", "Calendar", "CheckBox", "ComboBox", "Edit", "Hyperlink", "Image", "ListItem", "List", "Menu", "MenuBar",
        "MenuItem", "ProgressBar", "RadioButton", "ScrollBar", "Slider", "Spinner", "StatusBar", "Tab", "TabItem", "Text",
        "ToolBar", "ToolTip", "Tree", "TreeItem", "Custom", "Group", "Thumb", "DataGrid", "DataItem", "Document",
        "SplitButton", "Window", "Pane", "Header", "HeaderItem", "Table", "TitleBar", "Separator", "SemanticZoom", "AppBar",
    ];
    match NAMES.get((id - 50000) as usize) {
        Some(name) if id >= 50000 => format!("{name}Control"),
        _ => String::new(),
    }
}

struct Ui {
    api: IUIAutomation,
    walker: IUIAutomationTreeWalker,
}

fn name(e: &El) -> String {
    unsafe { e.CurrentName() }.map(|b| b.text()).unwrap_or_default()
}
fn meta(e: &El) -> Meta {
    unsafe {
        (
            name(e),
            e.CurrentAutomationId().map(|b| b.text()).unwrap_or_default(),
            e.CurrentControlType().map(|t| type_name(t.0)).unwrap_or_default(),
        )
    }
}
fn enabled(e: &El) -> bool {
    unsafe { e.CurrentIsEnabled() }.map(|b| b.as_bool()).unwrap_or(false)
}

/// Activate a control by its accessibility pattern. Never the pointer or keyboard.
fn invoke_control(e: &El) -> R<&'static str> {
    let mut errors = Vec::new();
    unsafe {
        match e.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
            Ok(p) => match p.Invoke() {
                Ok(()) => return Ok("Invoke"),
                Err(err) => errors.push(err.to_string()),
            },
            Err(_) => {}
        }
        match e.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId) {
            Ok(p) => match p.DoDefaultAction() {
                Ok(()) => return Ok("DoDefaultAction"),
                Err(err) => errors.push(err.to_string()),
            },
            Err(_) => {}
        }
    }
    Err(format!("Control does not expose a usable activation pattern: {}", errors.join("; ")))
}

fn is_selected(e: &El) -> Option<bool> {
    unsafe {
        e.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
            .and_then(|p| p.CurrentIsSelected())
            .ok()
            .map(|b| b.as_bool())
    }
}

impl Ui {
    fn new() -> R<Self> {
        unsafe {
            let api: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).es()?;
            let walker = api.ControlViewWalker().es()?;
            Ok(Ui { api, walker })
        }
    }

    fn children(&self, e: &El) -> Vec<El> {
        let mut out = Vec::new();
        unsafe {
            let mut next = self.walker.GetFirstChildElement(e).ok();
            while let Some(child) = next {
                next = self.walker.GetNextSiblingElement(&child).ok();
                out.push(child);
            }
        }
        out
    }

    fn ancestry(&self, e: &El) -> Vec<Meta> {
        let mut result = Vec::new();
        let mut current = e.clone();
        for _ in 0..16 {
            match unsafe { self.walker.GetParentElement(&current) } {
                Ok(parent) => {
                    result.push(meta(&parent));
                    current = parent;
                }
                Err(_) => break,
            }
        }
        result
    }

    /// Depth-first walk of descendants; `visit` returns false to stop.
    fn walk(&self, root: &El, max_depth: usize, visit: &mut dyn FnMut(&El, usize) -> bool) {
        let mut stack: Vec<(El, usize)> = self.children(root).into_iter().rev().map(|c| (c, 1)).collect();
        while let Some((e, depth)) = stack.pop() {
            if !visit(&e, depth) {
                return;
            }
            if depth < max_depth {
                stack.extend(self.children(&e).into_iter().rev().map(|c| (c, depth + 1)));
            }
        }
    }

    fn type_condition(&self, types: &[i32]) -> R<IUIAutomationCondition> {
        unsafe {
            let mut condition = self.api.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(types[0])).es()?;
            for t in &types[1..] {
                let other = self.api.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(*t)).es()?;
                condition = self.api.CreateOrCondition(&condition, &other).es()?;
            }
            Ok(condition)
        }
    }

    fn collect(array: windows::core::Result<IUIAutomationElementArray>) -> R<Vec<El>> {
        unsafe {
            // A null array means no matches.
            let Ok(array) = array else { return Ok(Vec::new()) };
            let mut out = Vec::new();
            for i in 0..array.Length().es()? {
                out.push(array.GetElement(i).es()?);
            }
            Ok(out)
        }
    }

    /// All descendants of the given control types, searched by UIA itself.
    fn controls(&self, root: &El, types: &[i32], depth: usize) -> Vec<El> {
        let native = self.type_condition(types).and_then(|c| Self::collect(unsafe { root.FindAll(TreeScope_Descendants, &c) }));
        match native {
            Ok(found) => found,
            Err(_) => {
                let names: Vec<String> = types.iter().map(|t| type_name(*t)).collect();
                let mut out = Vec::new();
                self.walk(root, depth, &mut |e, _| {
                    if names.contains(&meta(e).2) {
                        out.push(e.clone());
                    }
                    true
                });
                out
            }
        }
    }

    /// Raw-view search with cached name/id/type, for speed on large windows.
    fn cached(&self, root: &El, types: &[i32]) -> R<Vec<(El, String, String, i32)>> {
        unsafe {
            let request = self.api.CreateCacheRequest().es()?;
            request.SetTreeFilter(&self.api.RawViewCondition().es()?).es()?;
            for property in [UIA_NamePropertyId, UIA_AutomationIdPropertyId, UIA_ControlTypePropertyId] {
                request.AddProperty(property).es()?;
            }
            let found = Self::collect(root.FindAllBuildCache(TreeScope_Descendants, &self.type_condition(types)?, &request))?;
            Ok(found
                .into_iter()
                .filter_map(|e| {
                    let kind = e.CachedControlType().ok()?.0;
                    if !types.contains(&kind) {
                        return None;
                    }
                    let n = e.CachedName().map(|b| b.text()).unwrap_or_default();
                    let a = e.CachedAutomationId().map(|b| b.text()).unwrap_or_default();
                    Some((e, n, a, kind))
                })
                .collect())
        }
    }

    fn find_window(&self) -> R<El> {
        let root = unsafe { self.api.GetRootElement() }.es()?;
        let tops = self.children(&root);
        let mut ranked: Vec<(i32, El)> = Vec::new();
        for c in &tops {
            let pid = unsafe { c.CurrentProcessId() }.unwrap_or(0) as u32;
            if is_apple_process(pid) {
                ranked.push((if name(c).to_lowercase().contains("apple music") { 3 } else { 1 }, c.clone()));
            }
        }
        // A packaged app can be hosted by a separate top-level window process.
        if ranked.is_empty() {
            for c in &tops {
                if name(c).trim().to_lowercase() != "apple music" {
                    continue;
                }
                let hosted = self.children(c).iter().any(|k| is_apple_process(unsafe { k.CurrentProcessId() }.unwrap_or(0) as u32));
                if hosted {
                    ranked.push((2, c.clone()));
                }
            }
        }
        first_max(ranked, |(score, _)| *score).map(|(_, e)| e).ok_or_else(|| "Open the Apple Music desktop window first".to_string())
    }
}

/// Like Python's max(): the first of equally ranked items wins.
fn first_max<T>(items: Vec<T>, key: impl Fn(&T) -> i32) -> Option<T> {
    let mut best: Option<T> = None;
    for item in items {
        if best.as_ref().is_none_or(|b| key(&item) > key(b)) {
            best = Some(item);
        }
    }
    best
}

fn meta_json((n, a, k): &Meta) -> Value {
    json!({"name": n, "id": a, "type": k})
}

fn write_json(file: &str, value: &Value) {
    let _ = std::fs::write(root().join(file), serde_json::to_string_pretty(value).unwrap_or_default());
}

// ---------------------------------------------------------------- modes

fn mode_control_value(kind: &str, e: &El) -> Option<Value> {
    // Prefer an explicit current-state description over a generic label or an
    // action tooltip. Legacy accessibility often exposes the useful text.
    let mut descriptions: Vec<String> = Vec::new();
    unsafe {
        for text in [e.CurrentName(), e.CurrentItemStatus(), e.CurrentHelpText()] {
            descriptions.extend(text.ok().map(|b| b.text()));
        }
        if let Ok(legacy) = e.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId) {
            for text in [legacy.CurrentName(), legacy.CurrentValue(), legacy.CurrentDescription()] {
                descriptions.extend(text.ok().map(|b| b.text()));
            }
        }
        for text in &descriptions {
            let parsed = if kind == "shuffle" { parse_shuffle(text).map(Value::from) } else { parse_repeat(text).map(Value::from) };
            if parsed.is_some() {
                return parsed;
            }
        }
        if let Ok(state) = e.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId).and_then(|p| p.CurrentToggleState()) {
            if kind == "shuffle" && (state.0 == 0 || state.0 == 1) {
                return Some(Value::from(state.0 == 1));
            }
            // For a three-state repeat control, On does not distinguish All from One.
            if kind == "repeat" && state.0 == 0 {
                return Some(Value::from("Off"));
            }
        }
    }
    if kind == "shuffle" {
        return is_selected(e).map(Value::from);
    }
    None
}

fn mode_snapshot(kind: &str, e: &El) -> Value {
    let (n, a, k) = meta(e);
    let mut out = json!({"kind": kind, "Name": n, "AutomationId": a, "ControlTypeName": k, "IsEnabled": enabled(e)});
    unsafe {
        out["ItemStatus"] = json!(e.CurrentItemStatus().map(|b| b.text()).unwrap_or_default());
        out["HelpText"] = json!(e.CurrentHelpText().map(|b| b.text()).unwrap_or_default());
        out["IsOffscreen"] = json!(e.CurrentIsOffscreen().map(|b| b.as_bool()).unwrap_or(false));
        if let Ok(state) = e.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId).and_then(|p| p.CurrentToggleState()) {
            out["toggle"] = json!(state.0);
        }
        if let Ok(legacy) = e.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId) {
            let text = |r: windows::core::Result<windows::core::BSTR>| r.ok().map(|b| b.text());
            out["legacy"] = json!({
                "Name": text(legacy.CurrentName()), "Value": text(legacy.CurrentValue()),
                "Description": text(legacy.CurrentDescription()), "DefaultAction": text(legacy.CurrentDefaultAction()),
            });
        }
    }
    out["observed"] = mode_control_value(kind, e).unwrap_or(Value::Null);
    out
}

struct Modes<'a> {
    ui: &'a Ui,
    win: &'a El,
    selected: HashMap<&'static str, El>,
    candidates: Vec<(&'static str, i32, El)>,
    last_scan: Instant,
    acted: bool,
}

type Reading = (Option<bool>, Option<&'static str>);

impl Modes<'_> {
    fn rescan(&mut self) {
        self.selected.clear();
        self.candidates.clear();
        self.last_scan = Instant::now();
        let Ok(found) = self.ui.cached(self.win, &[BUTTON, CHECKBOX, RADIO, CUSTOM]) else { return };
        let mut ranked: HashMap<&'static str, Vec<(i32, El)>> = HashMap::new();
        for (e, n, a, kind_id) in found {
            for kind in ["shuffle", "repeat"] {
                if !token(&n).contains(kind) && !token(&a).contains(kind) {
                    continue;
                }
                let score = mode_candidate(kind, &n, &a, &type_name(kind_id), &self.ui.ancestry(&e));
                if score >= 20 && unsafe { e.CurrentIsEnabled() }.map(|b| b.as_bool()).unwrap_or(true) {
                    self.candidates.push((kind, score, e.clone()));
                    if score >= 80 {
                        ranked.entry(kind).or_default().push((score, e.clone()));
                    }
                }
            }
        }
        for (kind, mut rows) in ranked {
            rows.sort_by(|x, y| y.0.cmp(&x.0));
            // Only an unambiguous best candidate is ever used.
            if rows.len() == 1 || rows[0].0 > rows[1].0 {
                self.selected.insert(kind, rows.swap_remove(0).1);
            }
        }
    }

    fn values(&self) -> Reading {
        let shuffle = self.selected.get("shuffle").and_then(|e| mode_control_value("shuffle", e)).and_then(|v| v.as_bool());
        let repeat = self.selected.get("repeat").and_then(|e| mode_control_value("repeat", e)).and_then(|v| match v.as_str() {
            Some("Off") => Some("Off"),
            Some("All") => Some("All"),
            Some("One") => Some("One"),
            _ => None,
        });
        (shuffle, repeat)
    }

    fn read(&mut self) -> Reading {
        // Accessible names may change in place, or the app may replace the control.
        const STALE: Duration = Duration::from_millis(400);
        if self.acted && self.last_scan.elapsed() >= STALE {
            self.rescan();
        }
        let mut result = self.values();
        if (result.0.is_none() || result.1.is_none()) && self.last_scan.elapsed() >= STALE {
            self.rescan();
            result = self.values();
        }
        result
    }

    fn activate(&mut self, kind: &'static str) -> R<()> {
        let Some(e) = self.selected.get(kind) else { return Err(format!("No unambiguous {kind} transport control")) };
        self.acted = true;
        unsafe {
            // Native button action; repeat cycles through its three native states.
            if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
                p.Invoke().es()?;
            } else if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
                p.Toggle().es()?;
            } else {
                invoke_control(e)?;
            }
        }
        self.rescan(); // the app may have replaced the control
        Ok(())
    }

    fn change(&mut self, op: &str) -> R<Reading> {
        let mut current = self.read();
        if op == "mode_read" {
            return Ok(current);
        }
        let target = mode_target(op, current.0, current.1)?;
        // Never click blindly: verify each transition before another click.
        for kind in ["shuffle", "repeat"] {
            let reached = |c: &Reading| if kind == "shuffle" { c.0 == Some(target.0) } else { c.1 == Some(target.1) };
            let unknown = |c: &Reading| if kind == "shuffle" { c.0.is_none() } else { c.1.is_none() };
            let differs = |x: &Reading, y: &Reading| if kind == "shuffle" { x.0 != y.0 } else { x.1 != y.1 };
            for _ in 0..3 {
                if reached(&current) {
                    break;
                }
                if unknown(&current) {
                    return Err(format!("Cannot read {kind} state; open Apple Music and play a song"));
                }
                let before = current;
                self.activate(kind)?;
                let mut changed = false;
                for _ in 0..15 {
                    sleep(Duration::from_millis(150));
                    current = self.read();
                    if !unknown(&current) && differs(&current, &before) {
                        changed = true;
                        break;
                    }
                }
                if !changed {
                    return Err(format!("{kind} control did not report a state change"));
                }
            }
            if !reached(&current) {
                return Err(format!("Could not set {kind}"));
            }
        }
        if current != (Some(target.0), Some(target.1)) {
            return Err("Apple Music did not confirm requested playback mode".into());
        }
        Ok(current)
    }
}

fn run_modes(ui: &Ui, win: &El, op: &str) -> R<Value> {
    let mut modes = Modes { ui, win, selected: HashMap::new(), candidates: Vec::new(), last_scan: Instant::now(), acted: false };
    modes.rescan();
    let outcome = modes.change(op).and_then(|reading| match reading {
        (Some(shuffle), Some(repeat)) => Ok((shuffle, repeat)),
        _ => Err("Cannot determine current shuffle/repeat state".to_string()),
    });
    match outcome {
        Ok((shuffle, repeat)) => {
            Ok(json!({"shuffle": shuffle, "repeat_mode": repeat, "mode": mode_label(Some(shuffle), Some(repeat))}))
        }
        Err(error) => {
            if op != "mode_read" || !root().join("mode-diagnostic.json").exists() {
                let candidates: Vec<Value> = modes
                    .candidates
                    .iter()
                    .take(40)
                    .map(|(kind, score, e)| {
                        let mut snapshot = mode_snapshot(kind, e);
                        snapshot["score"] = json!(score);
                        snapshot
                    })
                    .collect();
                let selected: serde_json::Map<String, Value> =
                    modes.selected.iter().map(|(k, e)| (k.to_string(), mode_snapshot(k, e))).collect();
                write_json(
                    "mode-diagnostic.json",
                    &json!({"operation": op, "error": error, "window": meta_json(&meta(win)), "candidates": candidates, "selected": selected}),
                );
            }
            Err(error)
        }
    }
}

// ------------------------------------------------------------- playlists

const PLAYLIST_TYPES: [i32; 6] = [LIST_ITEM, TREE_ITEM, DATA_ITEM, BUTTON, HYPERLINK, CUSTOM];

fn explicit_playlist_id(aid: &str) -> bool {
    let t = token(aid);
    ["ikindeplaylist", "kindplaylist", "kindeplaylist"].iter().any(|x| t.contains(x))
}

struct Playlists<'a> {
    ui: &'a Ui,
    win: &'a El,
}

impl Playlists<'_> {
    fn native_items(&self) -> R<Vec<(El, Meta, Vec<Meta>)>> {
        Ok(self
            .ui
            .cached(self.win, &PLAYLIST_TYPES)?
            .into_iter()
            .map(|(e, n, a, kind)| {
                let ancestors = if explicit_playlist_id(&a) { Vec::new() } else { self.ui.ancestry(&e) };
                (e, (n, a, type_name(kind)), ancestors)
            })
            .collect())
    }

    fn tree_items(&self) -> Vec<(El, Meta, Vec<Meta>)> {
        let mut rows = Vec::new();
        let mut parents: Vec<(usize, Meta)> = Vec::new();
        self.ui.walk(self.win, 40, &mut |e, depth| {
            let m = meta(e);
            while parents.last().is_some_and(|p| p.0 >= depth) {
                parents.pop();
            }
            rows.push((e.clone(), m.clone(), parents.iter().map(|p| p.1.clone()).collect()));
            parents.push((depth, m));
            rows.len() < 6000
        });
        rows
    }

    fn choose(rows: Vec<(El, Meta, Vec<Meta>)>) -> Vec<(String, El)> {
        let plain: Vec<(Meta, Vec<Meta>)> = rows.iter().map(|(_, m, a)| (m.clone(), a.clone())).collect();
        playlist_candidates(&plain).into_iter().map(|(label, index)| (label, rows[index].0.clone())).collect()
    }

    fn discover(&self) -> Vec<(String, El)> {
        match self.native_items() {
            Ok(rows) => {
                let found = Self::choose(rows);
                if !found.is_empty() {
                    return found;
                }
            }
            Err(e) => info!("Native playlist scan fallback: {e}"),
        }
        Self::choose(self.tree_items())
    }

    fn dump(&self) {
        let tree: Vec<Value> = self
            .tree_items()
            .iter()
            .map(|(_, (n, a, k), anc)| {
                let parents: Vec<Value> = anc.iter().rev().take(6).rev().map(meta_json).collect();
                json!({"name": n, "id": a, "type": k, "parents": parents})
            })
            .collect();
        let native = match self.native_items() {
            Ok(rows) => Value::from(
                rows.iter()
                    .map(|(_, (n, a, k), anc)| {
                        json!({"name": n, "id": a, "type": k, "parents": anc.iter().take(6).map(meta_json).collect::<Vec<_>>()})
                    })
                    .collect::<Vec<_>>(),
            ),
            Err(e) => json!({"error": e}),
        };
        write_json("uia-diagnostic.json", &json!({"window": meta_json(&meta(self.win)), "tree": tree, "native_list_items": native}));
    }

    /// Only unique, non-empty automation IDs are cached; anything ambiguous
    /// goes through full discovery again.
    fn save_locators(&self, choices: &[(String, El)]) {
        let rows: Vec<(String, Meta)> = choices.iter().map(|(label, e)| (label.clone(), meta(e))).collect();
        let mut out = serde_json::Map::new();
        for (label, (n, a, k)) in &rows {
            if !a.is_empty() && rows.iter().filter(|(_, m)| m.1 == *a).count() == 1 {
                out.insert(label.clone(), json!({"name": n, "id": a, "kind": k}));
            }
        }
        if let Err(e) = write_atomic(&root().join("playlist-locators.json"), &Value::Object(out).to_string()) {
            info!("Playlist locator cache unavailable: {e}");
        }
    }

    fn resolve_locator(&self, choice: &str) -> Option<El> {
        let text = std::fs::read_to_string(root().join("playlist-locators.json")).ok()?;
        let cache: Value = serde_json::from_str(&text).ok()?;
        let locator = cache.get(choice)?;
        let field = |key: &str| locator.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
        let wanted: Meta = (field("name")?, field("id")?, field("kind")?);
        let condition = unsafe { self.ui.api.CreatePropertyCondition(UIA_AutomationIdPropertyId, &VARIANT::from(wanted.1.as_str())) }.ok()?;
        let found = Ui::collect(unsafe { self.win.FindAll(TreeScope_Descendants, &condition) }).ok()?;
        let mut hits = Vec::new();
        for e in found {
            let m = meta(&e);
            if m != wanted {
                continue;
            }
            // Revalidate generic rows as playlist sidebar entries, not song rows.
            let ancestors = if explicit_playlist_id(&m.1) { Vec::new() } else { self.ui.ancestry(&e) };
            if !playlist_candidates(&[(m, ancestors)]).is_empty() {
                hits.push(e);
            }
        }
        if hits.len() == 1 {
            hits.pop()
        } else {
            None
        }
    }

    fn buttons(&self, root: &El) -> Vec<El> {
        self.ui.controls(root, &[BUTTON], 12)
    }

    fn labelled(&self, root: &El, playlist: &str) -> bool {
        self.ui.controls(root, &[TEXT, HEADER], 4).iter().take(20).any(|x| normalized(&name(x)) == normalized(playlist))
    }

    fn lists(&self) -> Vec<El> {
        self.ui.controls(self.win, &[LIST], 32)
    }

    /// Track lists whose first row is the header of the wanted playlist.
    fn matching_headers(&self, playlist: &str) -> Vec<(El, El)> {
        let mut result = Vec::new();
        for listing in self.lists() {
            if token(&meta(&listing).1).contains("playqueue") {
                continue;
            }
            let Some(header) = self.ui.children(&listing).into_iter().next() else { continue };
            // The header may have a blank accessible name and a nested title.
            if header_matches(&name(&header), playlist) || self.labelled(&header, playlist) {
                result.push((listing, header));
            }
        }
        result
    }

    /// Search narrow, verified playlist scopes first; wide searches come last.
    fn find_play(&self, playlist: &str, item: &El) -> Option<(i32, El, &'static str)> {
        let headers = self.matching_headers(playlist);
        let pick = |candidates: Vec<(i32, El, &'static str)>| first_max(candidates, |c| c.0);

        let mut candidates = Vec::new();
        for (_, header) in &headers {
            for b in self.buttons(header) {
                let (n, a, _) = meta(&b);
                let score = play_button_score(&n, &a, playlist, true);
                if score > 0 && enabled(&b) {
                    candidates.push((score, b, "playlist header"));
                }
            }
        }
        if !candidates.is_empty() {
            return pick(candidates);
        }
        for (listing, _) in &headers {
            for b in self.buttons(listing) {
                let (n, a, _) = meta(&b);
                let mut score = play_button_score(&n, &a, playlist, false);
                if score == 0 && PLAY_IDS.contains(&token(&a).as_str()) {
                    score = play_button_score(&n, &a, playlist, true);
                }
                if score > 0 && enabled(&b) {
                    candidates.push((score, b, "playlist list"));
                }
            }
        }
        if !candidates.is_empty() {
            return pick(candidates);
        }
        if is_selected(item) != Some(true) {
            return None;
        }
        for group in self.ui.controls(self.win, &[GROUP, PANE], 24) {
            let (gn, ga, _) = meta(&group);
            let named = header_matches(&gn, playlist);
            if !(named || token(&ga).contains("playlistheader")) {
                continue;
            }
            if !named && !self.labelled(&group, playlist) {
                continue;
            }
            for b in self.buttons(&group) {
                let (n, a, _) = meta(&b);
                let score = play_button_score(&n, &a, playlist, true);
                if score > 0 && enabled(&b) {
                    candidates.push((score - 5, b, "named playlist header group"));
                }
            }
        }
        if !candidates.is_empty() {
            return pick(candidates);
        }
        for b in self.buttons(self.win) {
            let (n, a, _) = meta(&b);
            let score = play_button_score(&n, &a, playlist, false);
            if score > 0 && enabled(&b) {
                candidates.push((score - 15, b, "selected playlist named button"));
            }
        }
        pick(candidates)
    }

    fn run(&self, op: &str, choice: Option<&str>, timing: &dyn Fn(&str)) -> R<Value> {
        let mut item = None;
        if op == "play" {
            item = choice.and_then(|c| self.resolve_locator(c));
            timing(if item.is_some() { "cached lookup hit" } else { "cached lookup miss" });
        }
        if item.is_none() {
            let mut choices = self.discover();
            if choices.is_empty() {
                // Expand only an actual collapsed Playlists section, never click an arbitrary row.
                let mut target = None;
                self.ui.walk(self.win, 32, &mut |e, _| {
                    if name(e).trim().to_lowercase() != "playlists" {
                        return true;
                    }
                    let collapsed = unsafe {
                        e.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                            .ok()
                            .filter(|p| p.CurrentExpandCollapseState().is_ok_and(|s| s.0 == 0))
                    };
                    target = collapsed;
                    target.is_none()
                });
                if let Some(pattern) = target {
                    if unsafe { pattern.Expand() }.is_ok() {
                        sleep(Duration::from_millis(600));
                    }
                }
                choices = self.discover();
            }
            info!("Playlist discovery: {} item(s)", choices.len());
            self.save_locators(&choices);
            timing("full discovery");
            if op == "list" {
                let mut names: Vec<String> = choices.into_iter().map(|(label, _)| label).collect();
                names.sort_by_key(|n| n.to_lowercase());
                return Ok(Value::from(names));
            }
            item = choices.into_iter().find(|(label, _)| Some(label.as_str()) == choice).map(|(_, e)| e);
        }
        let Some(item) = item else { return Err("Playlist not visible; expand Playlists and refresh".into()) };
        let playlist = name(&item).trim().to_string();
        // Prefer the selection pattern for sidebar navigation; Invoke is a fallback.
        let selected = unsafe {
            item.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId).and_then(|p| p.Select())
        };
        match selected {
            Ok(()) => info!("Playlist navigation: SelectionItem.Select {playlist:?}"),
            Err(_) => info!("Playlist navigation: {} {playlist:?}", invoke_control(&item)?),
        }
        timing("navigation requested");

        let started = Instant::now();
        let mut navigation_retry = false;
        while started.elapsed() < Duration::from_secs(12) {
            if let Some((_, button, scope)) = self.find_play(&playlist, &item) {
                timing(&format!("Play control located: {scope}"));
                info!("Playlist Play candidate {scope} {:?}", meta(&button));
                match invoke_control(&button) {
                    Ok(method) => {
                        timing("Play requested");
                        info!("Playlist Play requested via {method}");
                        return Ok(json!({"playlist": playlist, "method": method, "scope": scope}));
                    }
                    Err(e) => {
                        warn!("Playlist Play activation failed: {e}");
                        break;
                    }
                }
            }
            if !navigation_retry && started.elapsed() > Duration::from_secs(2) && self.matching_headers(&playlist).is_empty() {
                navigation_retry = true;
                match invoke_control(&item) {
                    Ok(method) => info!("Playlist navigation retry via {method}"),
                    Err(e) => info!("Playlist navigation retry unavailable: {e}"),
                }
            }
            sleep(Duration::from_millis(100));
        }
        // No simulated clicks or keys as a last resort: those could interrupt a
        // running game. Save a targeted report instead.
        let lists: Vec<Value> = self
            .lists()
            .iter()
            .map(|l| {
                let first: Vec<Value> = self.ui.children(l).iter().take(4).map(|c| meta_json(&meta(c))).collect();
                json!({"control": meta_json(&meta(l)), "first_children": first})
            })
            .collect();
        let buttons: Vec<Value> = self.buttons(self.win).iter().take(400).map(|b| meta_json(&meta(b))).collect();
        write_json(
            "playlist-play-diagnostic.json",
            &json!({"playlist": playlist, "selected": is_selected(&item).unwrap_or(false), "window": meta_json(&meta(self.win)), "lists": lists, "buttons": buttons}),
        );
        Err("Playlist Play control not activated; see playlist-play-diagnostic.json and uia-worker.log".into())
    }
}

pub fn run(op: &str, choice: Option<&str>) -> R<Value> {
    let started = Instant::now();
    let timing = |stage: &str| info!("UIA {op} {stage}: {:.0} ms", started.elapsed().as_secs_f64() * 1000.0);
    let ui = Ui::new()?;
    let win = ui.find_window()?;
    if MODE_ACTIONS.contains(&op) || op == "mode_read" {
        return run_modes(&ui, &win, op);
    }
    let playlists = Playlists { ui: &ui, win: &win };
    match op {
        "diagnostic" => {
            playlists.dump();
            Ok(json!([]))
        }
        "list" | "play" => {
            timing("window located");
            playlists.run(op, choice, &timing)
        }
        _ => Err(format!("Unknown UI operation {op}")),
    }
}
