//! Per-application volume and mute through Core Audio. Only sessions that
//! match Apple Music are touched: never the endpoint master volume, the
//! system sounds session, or any other application.
use std::collections::HashMap;

use serde_json::{json, Value};
use windows::core::{Interface, PWSTR};
use windows::Win32::Media::Audio::{
    eRender, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator,
    DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, CLSCTX_INPROC_SERVER};

use crate::text::apple_audio_identity;
use crate::util::{clamp, file_name, process_path, root, Es, R};
use crate::{info, warn};

pub struct Audio {
    /// Volume to restore on unmute, per matched session.
    mute_restore: HashMap<String, f64>,
}

struct Row {
    endpoint: String,
    pid: u32,
    name: String,
    path: String,
    identifier: String,
    instance: String,
    state: i32,
    volume: Option<ISimpleAudioVolume>,
}

unsafe fn take_pwstr(p: windows::core::Result<PWSTR>) -> String {
    match p {
        Ok(p) if !p.is_null() => {
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const _));
            s
        }
        _ => String::new(),
    }
}

fn enumerate() -> windows::core::Result<(Vec<Row>, Vec<String>)> {
    let mut rows = Vec::new();
    let mut errors = Vec::new();
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)?;
        let devices = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for i in 0..devices.GetCount()? {
            let result = (|| -> windows::core::Result<()> {
                let device = devices.Item(i)?;
                let endpoint = take_pwstr(device.GetId());
                let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
                let sessions = manager.GetSessionEnumerator()?;
                for j in 0..sessions.GetCount()? {
                    let row = (|| -> windows::core::Result<Row> {
                        let control: IAudioSessionControl2 = sessions.GetSession(j)?.cast()?;
                        let pid = control.GetProcessId().unwrap_or(0);
                        let path = process_path(pid).unwrap_or_default();
                        Ok(Row {
                            endpoint: endpoint.clone(),
                            pid,
                            name: file_name(&path),
                            path,
                            identifier: take_pwstr(control.GetSessionIdentifier()),
                            instance: take_pwstr(control.GetSessionInstanceIdentifier()),
                            state: control.GetState().map(|s| s.0).unwrap_or(-1),
                            volume: control.cast::<ISimpleAudioVolume>().ok(),
                        })
                    })();
                    match row {
                        Ok(row) => rows.push(row),
                        Err(e) => errors.push(format!("Session: {e}")),
                    }
                }
                Ok(())
            })();
            if let Err(e) = result {
                errors.push(format!("Endpoint: {e}"));
            }
        }
    }
    Ok((rows, errors))
}

fn write_report(report: &[Value], errors: &[String]) {
    let text = serde_json::to_string_pretty(&json!({"sessions": report, "errors": errors})).unwrap_or_default();
    let _ = std::fs::write(root().join("audio-diagnostic.json"), text);
}

impl Audio {
    pub fn load() -> Self {
        let mut mute_restore = HashMap::new();
        if let Ok(text) = std::fs::read_to_string(root().join("mute-restore.json")) {
            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) {
                for (k, v) in map {
                    if let Some(level) = v.as_f64().and_then(|x| clamp(x, 0.0, 1.0).ok()) {
                        mute_restore.insert(k, level);
                    }
                }
            }
        }
        Audio { mute_restore }
    }

    fn persist(&self) {
        let text = serde_json::to_string(&self.mute_restore).unwrap_or_default();
        if std::fs::write(root().join("mute-restore.json"), text).is_err() {
            warn!("Could not persist mute restore volumes");
        }
    }

    /// `op` is read, set, delta, mute or diagnostic. Returns (volume %, muted),
    /// or (None, None) when Apple Music has no audio session.
    pub fn run(&mut self, op: &str, value: Option<f64>) -> R<(Option<i64>, Option<bool>)> {
        let (rows, mut errors) = enumerate().unwrap_or_else(|e| (Vec::new(), vec![e.to_string()]));
        let mut matches: Vec<(bool, ISimpleAudioVolume, String)> = Vec::new();
        let mut report = Vec::new();
        for row in &rows {
            // State 2 is an expired session.
            let matched = row.pid != 0 && row.state != 2 && apple_audio_identity(&row.name, &row.path, &row.identifier);
            report.push(json!({
                "endpoint": row.endpoint, "pid": row.pid, "process": row.name, "path": row.path,
                "identifier": row.identifier, "state": row.state, "matched": matched,
            }));
            if matched {
                let id = [&row.instance, &row.identifier].into_iter().find(|s| !s.is_empty()).cloned().unwrap_or_else(|| row.pid.to_string());
                match &row.volume {
                    Some(v) => matches.push((row.state == 1, v.clone(), format!("{}|{}", row.endpoint, id))),
                    None => errors.push("Apple Music volume interface unavailable".into()),
                }
            }
        }
        if op == "diagnostic" || (matches.is_empty() && op != "read") {
            write_report(&report, &errors);
        }
        if op == "diagnostic" {
            return Ok((Some(matches.len() as i64), None));
        }
        if matches.is_empty() {
            return match errors.first() {
                Some(e) => Err(format!("No usable Apple Music audio session: {e}")),
                None => Ok((None, None)),
            };
        }
        // Active sessions first: inactive historical sessions must not determine state.
        let any_active = matches.iter().any(|(active, _, _)| *active);
        let chosen: Vec<(ISimpleAudioVolume, String)> =
            matches.into_iter().filter(|(active, _, _)| *active || !any_active).map(|(_, v, k)| (v, k)).collect();
        match self.apply(&chosen, op, value) {
            Ok((volume, muted)) => Ok((Some(volume), Some(muted))),
            Err(e) => {
                if op != "read" {
                    errors.push(e.clone());
                    write_report(&report, &errors);
                }
                Err(e)
            }
        }
    }

    fn effective(&mut self, v: &ISimpleAudioVolume, key: &str) -> R<f64> {
        let actual = unsafe { v.GetMasterVolume() }.es()? as f64;
        if self.mute_restore.contains_key(key) && actual > 0.0001 && !unsafe { v.GetMute() }.es()?.as_bool() {
            self.mute_restore.remove(key); // user changed volume externally
        }
        Ok(self.mute_restore.get(key).copied().unwrap_or(actual))
    }

    fn muted(&self, v: &ISimpleAudioVolume, key: &str) -> R<bool> {
        unsafe {
            Ok(v.GetMute().es()?.as_bool() || (self.mute_restore.contains_key(key) && v.GetMasterVolume().es()? <= 0.0001))
        }
    }

    fn apply(&mut self, sessions: &[(ISimpleAudioVolume, String)], op: &str, value: Option<f64>) -> R<(i64, bool)> {
        // Windows mute may be ignored by an app or driver; also set the matched
        // session scalar to zero, restoring the exact previous volume on unmute.
        let (primary, pk) = &sessions[0];
        match op {
            "set" | "delta" => {
                let value = value.ok_or("Invalid numeric input")?;
                let percent = if op == "set" { value } else { self.effective(primary, pk)? * 100.0 + value };
                let target = (clamp(percent, 0.0, 100.0)? / 100.0) as f32;
                for (v, k) in sessions {
                    if self.muted(v, k)? {
                        // Explicit volume adjustment unmutes, like many player sliders.
                        unsafe { v.SetMute(false, std::ptr::null()) }.es()?;
                        self.mute_restore.remove(k);
                    }
                    unsafe { v.SetMasterVolume(target, std::ptr::null()) }.es()?;
                }
                self.persist();
            }
            "mute" => {
                let target = !self.muted(primary, pk)?;
                if target {
                    for (v, k) in sessions {
                        let level = self.effective(v, k)?;
                        self.mute_restore.insert(k.clone(), level);
                    }
                    self.persist(); // record before zeroing audio, so a restart cannot strand volume
                    for (v, _) in sessions {
                        if let Err(e) = unsafe { v.SetMute(true, std::ptr::null()) } {
                            warn!("Apple Music native mute failed: {e}; using volume zero");
                        }
                        unsafe { v.SetMasterVolume(0.0, std::ptr::null()) }.es()?;
                    }
                } else {
                    for (v, k) in sessions {
                        if let Some(level) = self.mute_restore.get(k) {
                            unsafe { v.SetMasterVolume(*level as f32, std::ptr::null()) }.es()?;
                        }
                        if let Err(e) = unsafe { v.SetMute(false, std::ptr::null()) } {
                            warn!("Apple Music native unmute failed: {e}");
                        }
                        self.mute_restore.remove(k);
                    }
                    self.persist();
                }
                let actual = self.muted(primary, pk)?;
                info!("Apple Music mute requested={target} actual={actual} sessions={}", sessions.len());
                if actual != target {
                    return Err("Apple Music did not confirm mute change".into());
                }
            }
            _ => {}
        }
        Ok(((self.effective(primary, pk)? * 100.0).round() as i64, self.muted(primary, pk)?))
    }
}
