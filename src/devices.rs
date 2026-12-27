use crate::host::HostProxy;
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use crate::{
    audio::AudioBackend,
    brightness::{BrightnessBackend, DisplayInfo},
    host::HostEvent,
};

#[derive(Debug)]
pub struct AudioUpdate {
    pub entries: Vec<Value>,
    pub origin: Option<u32>,
    pub feedback: Option<(f64, f64)>,
    pub error: Option<String>,
}
#[derive(Debug)]
pub struct BrightnessUpdate {
    pub entries: Vec<Value>,
    pub origin: Option<u32>,
    pub error: Option<String>,
}
#[derive(Debug)]
enum AudioCommand {
    Adjust {
        origin: u32,
        source: String,
        delta: f64,
        created: Instant,
    },
    Mute {
        origin: u32,
        source: String,
        created: Instant,
    },
}
#[derive(Debug)]
struct BrightnessCommand {
    origin: u32,
    slots: Vec<u32>,
    ids: Vec<String>,
    delta: f64,
    created: Instant,
}
pub struct Devices {
    audio: SyncSender<AudioCommand>,
    brightness: SyncSender<BrightnessCommand>,
    stop: Arc<AtomicBool>,
}
impl Devices {
    pub fn start(
        proxy: HostProxy,
        mock: bool,
        read_only: bool,
        root: PathBuf,
        displays: Vec<DisplayInfo>,
    ) -> Self {
        let (audio_tx, audio_rx) = mpsc::sync_channel(16);
        let (brightness_tx, brightness_rx) = mpsc::sync_channel(8);
        let stop = Arc::new(AtomicBool::new(false));
        let audio_stop = stop.clone();
        let brightness_stop = stop.clone();
        let audio_proxy = proxy.clone();
        let audio_root = root.clone();
        thread::Builder::new()
            .name("goxlr-audio".into())
            .spawn(move || {
                audio_worker(
                    audio_rx,
                    audio_proxy,
                    mock,
                    read_only,
                    audio_root,
                    audio_stop,
                )
            })
            .expect("audio worker");
        thread::Builder::new()
            .name("goxlr-brightness".into())
            .spawn(move || {
                brightness_worker(
                    brightness_rx,
                    proxy,
                    mock,
                    read_only,
                    root,
                    displays,
                    brightness_stop,
                )
            })
            .expect("brightness worker");
        Self {
            audio: audio_tx,
            brightness: brightness_tx,
            stop,
        }
    }
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
    }
    pub fn adjust_audio(&self, origin: u32, source: String, delta: f64) -> Result<(), String> {
        self.audio
            .try_send(AudioCommand::Adjust {
                origin,
                source,
                delta,
                created: Instant::now(),
            })
            .map_err(queue_error)
    }
    pub fn toggle_mute(&self, origin: u32, source: String) -> Result<(), String> {
        self.audio
            .try_send(AudioCommand::Mute {
                origin,
                source,
                created: Instant::now(),
            })
            .map_err(queue_error)
    }
    pub fn adjust_brightness(
        &self,
        origin: u32,
        slots: Vec<u32>,
        ids: Vec<String>,
        delta: f64,
    ) -> Result<(), String> {
        self.brightness
            .try_send(BrightnessCommand {
                origin,
                slots,
                ids,
                delta,
                created: Instant::now(),
            })
            .map_err(queue_error)
    }
}
fn queue_error<T>(err: TrySendError<T>) -> String {
    match err {
        TrySendError::Full(_) => "Device busy. Wait for the current adjustment.".into(),
        TrySendError::Disconnected(_) => "Device adapter unavailable.".into(),
    }
}
fn row(
    id: &str,
    label: &str,
    group: &str,
    icon: &str,
    color: &str,
    level: Option<f64>,
    muted: Option<bool>,
    control: &str,
    kind: &str,
) -> Value {
    json!({
        "id": id, "label": label, "group": group, "icon": icon, "color": color,
        "level": level, "muted": muted, "enabled": level.is_some(), "controlId": control, "kind": kind,
        "levelConfirmed": level.is_some(), "observedLevel": level,
    })
}
const INTERNAL: &[(&str, &str, &str, &str, f64)] = &[
    ("Game", "Game", "gamepad-2", "var(--cyan)", 74.),
    ("Music", "Music", "music-2", "var(--violet)", 56.),
    ("Mic", "Microphone", "mic", "var(--mint)", 86.),
    ("System", "System", "monitor", "var(--blue)", 42.),
    ("Chat", "Chat", "message-circle", "var(--rose)", 64.),
    ("Sample", "Sample", "disc-3", "var(--violet)", 65.),
    ("Console", "Console", "gamepad-2", "var(--blue)", 55.),
    ("LineIn", "Line In", "audio-lines", "var(--cyan)", 60.),
    ("Headphones", "Headphones", "headphones", "var(--mint)", 70.),
    ("MicMonitor", "Mic Monitor", "mic", "var(--rose)", 35.),
    ("LineOut", "Line Out", "speaker", "var(--blue)", 50.),
];
pub fn initial_audio(mock: bool) -> Vec<Value> {
    let mut entries: Vec<Value> = INTERNAL
        .iter()
        .map(|(id, label, icon, color, level)| {
            row(
                id,
                label,
                "goxlr",
                icon,
                color,
                mock.then_some(*level),
                mock.then_some(false),
                id,
                "goxlr-channel",
            )
        })
        .collect();
    if mock {
        for (short, channel) in [
            ("chat", "Chat"),
            ("game", "Game"),
            ("music", "Music"),
            ("sample", "Sample"),
            ("system", "System"),
        ] {
            if let Some((_, label, icon, color, level)) = INTERNAL.iter().find(|v| v.0 == channel) {
                entries.push(row(
                    &format!("pc:out:{short}"),
                    &format!("{label} (TC-HELICON GoXLR)"),
                    "playback",
                    icon,
                    color,
                    Some(*level),
                    Some(false),
                    channel,
                    "goxlr-channel",
                ));
            }
        }
        for (id, label) in [
            ("broadcast", "Broadcast Stream Mix"),
            ("chat-mic", "Chat Mic"),
            ("sample", "Sample"),
        ] {
            let source = format!("pc:in:{id}");
            entries.push(row(
                &source,
                &format!("{label} (TC-HELICON GoXLR)"),
                "recording",
                "mic",
                "var(--mint)",
                Some(65.),
                Some(false),
                &source,
                "windows-endpoint",
            ));
        }
    }
    entries
}
pub fn mock_displays() -> Vec<DisplayInfo> {
    vec![
        DisplayInfo {
            id: "mock-display-left".into(),
            name: "Left monitor".into(),
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
            primary: false,
            dpi: 96,
        },
        DisplayInfo {
            id: "mock-display-primary".into(),
            name: "Primary monitor".into(),
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
            primary: true,
            dpi: 96,
        },
        DisplayInfo {
            id: "mock-display-right".into(),
            name: "Right monitor".into(),
            x: 2560,
            y: 0,
            width: 2560,
            height: 1440,
            primary: false,
            dpi: 96,
        },
    ]
}
pub fn initial_brightness(displays: &[DisplayInfo], mock: bool) -> Vec<Value> {
    displays.iter().map(|d| {
        let level = if mock { Some(match d.id.as_str() { "mock-display-left"=>45., "mock-display-right"=>80., _=>65. }) } else { None };
        json!({"id":d.id,"level":level,"enabled":level.is_some(),"error":if mock { Value::Null } else { json!("Checking brightness support") }})
    }).collect()
}
fn unavailable_audio(entries: &mut [Value]) {
    for entry in entries {
        if entry.is_object() {
            entry["enabled"] = json!(false);
            entry["level"] = Value::Null;
            entry["muted"] = Value::Null;
            entry["levelConfirmed"] = json!(false);
            entry["observedLevel"] = Value::Null;
            entry["error"] = json!("Audio source unavailable");
        }
    }
}
fn audio_row<'a>(entries: &'a [Value], source: &str) -> Option<&'a Value> {
    entries
        .iter()
        .find(|v| v["id"].as_str() == Some(source) && v["enabled"].as_bool() == Some(true))
}
fn mock_fail(root: &Path, key: &str, id: &str) -> bool {
    let Ok(text) = fs::read_to_string(root.join("mock-control.json")) else {
        return false;
    };
    if text.len() > 64 * 1024 {
        return false;
    }
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    value[key]
        .as_array()
        .map(|a| a.iter().any(|v| v.as_str() == Some(id)))
        .unwrap_or(false)
}
fn audit(root: &Path, name: &str, value: Value) {
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join(name))
    {
        let _ = writeln!(file, "{value}");
    }
}
fn mock_adjust(
    entries: &mut [Value],
    source: &str,
    delta: f64,
    root: &Path,
) -> Result<Option<(f64, f64)>, String> {
    let entry = audio_row(entries, source).ok_or("Audio source unavailable")?;
    let canonical = entry["controlId"]
        .as_str()
        .ok_or("Unknown audio target")?
        .to_string();
    if mock_fail(root, "failAudio", source) || mock_fail(root, "failAudio", &canonical) {
        return Err("Mock audio adjustment rejected".into());
    }
    let before = entry["level"].as_f64().ok_or("Unknown audio level")?;
    let after = (before + delta).clamp(0., 100.);
    for item in entries
        .iter_mut()
        .filter(|v| v["controlId"].as_str() == Some(canonical.as_str()))
    {
        item["level"] = json!(after);
        item["observedLevel"] = json!(after);
    }
    Ok((after != before).then_some((before, after)))
}
fn mock_mute(entries: &mut [Value], source: &str, root: &Path) -> Result<(), String> {
    let entry = audio_row(entries, source).ok_or("Audio source unavailable")?;
    let canonical = entry["controlId"]
        .as_str()
        .ok_or("Unknown audio target")?
        .to_string();
    if mock_fail(root, "failAudio", source) || mock_fail(root, "failAudio", &canonical) {
        return Err("Mock mute rejected".into());
    }
    let muted = !entry["muted"].as_bool().ok_or("Mute status unavailable")?;
    for item in entries
        .iter_mut()
        .filter(|v| v["controlId"].as_str() == Some(canonical.as_str()))
    {
        item["muted"] = json!(muted);
    }
    Ok(())
}
fn audio_worker(
    rx: Receiver<AudioCommand>,
    proxy: HostProxy,
    mock: bool,
    read_only: bool,
    root: PathBuf,
    stop: Arc<AtomicBool>,
) {
    // Device and COM interfaces remain on their designated worker thread.
    let mut native = (!mock).then(AudioBackend::new);
    let mut entries = initial_audio(mock);
    let mut refresh = true;
    loop {
        if stop.load(Ordering::Acquire) {
            break;
        }
        if refresh {
            if let Some(backend) = native.as_mut() {
                match backend.snapshot() {
                    Ok(new) => entries = new,
                    Err(_) => unavailable_audio(&mut entries),
                }
            }
            let _ = proxy.send_event(HostEvent::Audio(AudioUpdate {
                entries: entries.clone(),
                origin: None,
                feedback: None,
                error: None,
            }));
            refresh = false;
        }
        let command = match rx.recv_timeout(Duration::from_millis(1200)) {
            Ok(c) => c,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                refresh = true;
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if stop.load(Ordering::Acquire) {
            break;
        }
        let (origin, source, delta, kind, created) = match command {
            AudioCommand::Adjust {
                origin,
                source,
                delta,
                created,
            } => (origin, source, Some(delta), "audio_adjust", created),
            AudioCommand::Mute {
                origin,
                source,
                created,
            } => (origin, source, None, "audio_mute", created),
        };
        let mut feedback = None;
        let outcome = if created.elapsed() > Duration::from_secs(3) {
            Err("Audio adjustment expired; scroll again.".into())
        } else if read_only {
            Err("Read-only mode: device writes are disabled.".into())
        } else if audio_row(&entries, &source).is_none() {
            Err("Audio source unavailable.".into())
        } else if mock {
            if let Some(d) = delta {
                match mock_adjust(&mut entries, &source, d, &root) {
                    Ok(f) => {
                        feedback = f;
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            } else {
                mock_mute(&mut entries, &source, &root)
            }
        } else if let Some(backend) = native.as_mut() {
            let result = if let Some(d) = delta {
                backend.adjust(&source, d)
            } else {
                backend.toggle_mute(&source)
            };
            match result {
                Ok(new) => {
                    entries = new;
                    if delta.is_some() {
                        feedback = backend.take_feedback();
                    }
                    Ok(())
                }
                Err(_) => {
                    // Fail closed. Queued actions cannot run against stale, disconnected targets.
                    unavailable_audio(&mut entries);
                    Err("Audio adjustment was not confirmed. Refreshing device state.".into())
                }
            }
        } else {
            Err("Audio adapter unavailable.".into())
        };
        let error = outcome.err();
        if mock {
            if let Some(ref message) = error {
                audit(
                    &root,
                    "mock-errors.jsonl",
                    json!({"type":kind,"source":source,"delta":delta,"error":message}),
                );
            } else {
                audit(
                    &root,
                    "mock-actions.jsonl",
                    json!({"type":kind,"source":source,"delta":delta}),
                );
            }
        }
        let _ = proxy.send_event(HostEvent::Audio(AudioUpdate {
            entries: entries.clone(),
            origin: Some(origin),
            feedback,
            error,
        }));
    }
}
fn brightness_row<'a>(entries: &'a [Value], id: &str) -> Option<&'a Value> {
    entries
        .iter()
        .find(|v| v["id"].as_str() == Some(id) && v["enabled"].as_bool() == Some(true))
}
fn update_brightness(entries: &mut Vec<Value>, v: Value) {
    let Some(id) = v["id"].as_str() else {
        return;
    };
    if let Some(index) = entries
        .iter()
        .position(|entry| entry["id"].as_str() == Some(id))
    {
        entries[index] = v;
    } else {
        entries.push(v);
    }
}
fn brightness_worker(
    rx: Receiver<BrightnessCommand>,
    proxy: HostProxy,
    mock: bool,
    read_only: bool,
    root: PathBuf,
    displays: Vec<DisplayInfo>,
    stop: Arc<AtomicBool>,
) {
    let mut native = (!mock).then(BrightnessBackend::new);
    let mut entries = initial_brightness(&displays, mock);
    let mut refresh = true;
    loop {
        if stop.load(Ordering::Acquire) {
            break;
        }
        if refresh {
            if let Some(backend) = native.as_mut() {
                match backend.snapshot() {
                    Ok(new) => entries = new,
                    Err(_) => {
                        for entry in &mut entries {
                            entry["enabled"] = json!(false);
                            entry["level"] = Value::Null;
                            entry["error"] = json!("Brightness unavailable");
                        }
                    }
                }
            }
            let _ = proxy.send_event(HostEvent::Brightness(BrightnessUpdate {
                entries: entries.clone(),
                origin: None,
                error: None,
            }));
            refresh = false;
        }
        let command = match rx.recv_timeout(Duration::from_secs(15)) {
            Ok(c) => c,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                refresh = true;
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if stop.load(Ordering::Acquire) {
            break;
        }
        let mut errors = Vec::new();
        let mut applied = Vec::new();
        if command.created.elapsed() > Duration::from_secs(6) {
            errors.push("Brightness adjustment expired; scroll again.".to_string());
        } else if read_only {
            errors.push("Read-only mode: device writes are disabled.".to_string());
        } else if command
            .ids
            .iter()
            .any(|id| brightness_row(&entries, id).is_none())
        {
            errors.push("A selected monitor is unavailable.".into());
        } else {
            for (slot, id) in command.slots.iter().zip(&command.ids) {
                if stop.load(Ordering::Acquire) {
                    break;
                }
                if command.created.elapsed() > Duration::from_secs(6) {
                    errors.push(format!("Monitor {slot}: adjustment expired."));
                    continue;
                }
                let result = if mock {
                    if mock_fail(&root, "failBrightness", id) {
                        Err("Mock brightness adjustment rejected".into())
                    } else if let Some(entry) = brightness_row(&entries, id) {
                        match entry["level"].as_f64() {
                            Some(level) => Ok(
                                json!({"id":id,"enabled":true,"level":(level+command.delta).clamp(0.,100.),"error":null}),
                            ),
                            None => Err("Brightness unavailable".into()),
                        }
                    } else {
                        Err("Brightness unavailable".into())
                    }
                } else if let Some(backend) = native.as_mut() {
                    backend.adjust(id, command.delta)
                } else {
                    Err("Brightness adapter unavailable".into())
                };
                match result {
                    Ok(value) => {
                        let confirmed =
                            value["enabled"].as_bool() == Some(true) && value["error"].is_null();
                        update_brightness(&mut entries, value);
                        if confirmed {
                            applied.push(*slot);
                        } else {
                            errors.push(format!(
                                "Monitor {slot}: brightness adjustment was not confirmed."
                            ));
                        }
                    }
                    Err(_) => {
                        errors.push(format!(
                            "Monitor {slot}: brightness adjustment was not confirmed."
                        ));
                        if !mock {
                            update_brightness(
                                &mut entries,
                                json!({"id":id,"enabled":false,"level":null,"error":"Brightness adjustment not confirmed"}),
                            );
                        }
                    }
                }
            }
        }
        let error = (!errors.is_empty()).then(|| errors.join(" "));
        if mock {
            if !applied.is_empty() {
                audit(
                    &root,
                    "mock-actions.jsonl",
                    json!({"type":"brightness_adjust","slots":applied,"delta":command.delta}),
                );
            }
            if let Some(ref message) = error {
                audit(
                    &root,
                    "mock-errors.jsonl",
                    json!({"type":"brightness_adjust","slots":command.slots,"delta":command.delta,"error":message}),
                );
            }
        }
        let _ = proxy.send_event(HostEvent::Brightness(BrightnessUpdate {
            entries: entries.clone(),
            origin: Some(command.origin),
            error,
        }));
    }
}
