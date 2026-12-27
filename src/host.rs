//! Pure Win32 host; no browser or global input hooks.
use crate::{
    brightness::{discover_displays, DisplayInfo},
    devices::{self, AudioUpdate, BrightnessUpdate, Devices},
    gesture::{self, GestureState, MouseButton, Target},
    model::{OpacityTarget, PanelModel, Picker, View},
    platform,
    profile::Profile,
    render::{self, Action, Frame, Runtime},
};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender},
    time::{Duration, Instant},
};
use windows::core::{w, PCWSTR};
use windows::Win32::{
    Foundation::{
        CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT,
        POINT, RECT, WPARAM,
    },
    Graphics::Gdi::ScreenToClient,
    System::Threading::{CreateMutexW, GetCurrentThreadId},
    UI::{
        HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2},
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_LBUTTON,
            VK_LWIN, VK_MBUTTON, VK_MENU, VK_RBUTTON, VK_RWIN, VK_SHIFT,
        },
        Shell::{
            Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
        },
        WindowsAndMessaging::*,
    },
};
const WAKE: u32 = WM_APP + 1;
const TRAY: u32 = WM_APP + 2;
const WM_MOUSELEAVE: u32 = 0x02A3;
#[derive(Debug)]
pub enum HostEvent {
    Audio(AudioUpdate),
    Brightness(BrightnessUpdate),
}
#[derive(Clone)]
pub struct HostProxy {
    tx: Sender<HostEvent>,
    thread: u32,
}
impl HostProxy {
    pub fn send_event(&self, event: HostEvent) -> Result<(), ()> {
        self.tx.send(event).map_err(|_| ())?;
        let _ = unsafe { PostThreadMessageW(self.thread, WAKE, WPARAM(0), LPARAM(0)) };
        Ok(())
    }
}
struct Options {
    mock: bool,
    read_only: bool,
    offscreen: bool,
    smoke: bool,
    test: bool,
    root: PathBuf,
}
impl Options {
    fn parse() -> Result<Self, String> {
        let (mut mock, mut read_only, mut offscreen, mut smoke, mut test, mut path) =
            (false, false, false, false, false, None);
        let mut a = std::env::args_os().skip(1);
        while let Some(arg) = a.next() {
            match arg.to_str() {
                Some("--mock") => mock = true,
                Some("--read-only") => read_only = true,
                Some("--offscreen") => offscreen = true,
                Some("--smoke") => smoke = true,
                Some("--test") => test = true,
                Some("--profile") => path = Some(PathBuf::from(a.next().ok_or("Missing profile")?)),
                _ => return Err("Unknown option".into()),
            }
        }
        if mock && read_only
            || offscreen && !(mock || read_only)
            || smoke && !offscreen
            || test && !mock
        {
            return Err("Invalid test mode".into());
        }
        let default = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("No local app data")?)
            .join("FloatingGoXLRPanel");
        if (mock || read_only) && path.is_none() {
            return Err("Test mode requires separate profile.".into());
        }
        if !(mock || read_only) && path.is_some() {
            return Err("Custom profiles require explicit test mode.".into());
        }
        let root = path.unwrap_or(default.clone());
        if (mock || read_only)
            && (root
                .to_string_lossy()
                .eq_ignore_ascii_case(&default.to_string_lossy())
                || fs::canonicalize(&root)
                    .ok()
                    .zip(fs::canonicalize(&default).ok())
                    .is_some_and(|(a, b)| a == b))
        {
            return Err("Use isolated profile.".into());
        }
        Ok(Self {
            mock,
            read_only,
            offscreen,
            smoke,
            test,
            root,
        })
    }
}
struct MutexGuard(HANDLE);
impl Drop for MutexGuard {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}
fn normal_mutex() -> Result<MutexGuard, String> {
    let h = unsafe { CreateMutexW(None, false, w!("Local\\FloatingGoXLRPanel-PureRust")) }
        .map_err(|e| e.to_string())?;
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        let _ = unsafe { CloseHandle(h) };
        return Err("Panel already running.".into());
    }
    Ok(MutexGuard(h))
}
#[derive(Clone, Copy)]
struct WindowInput {
    slot: u32,
    hwnd: usize,
    msg: u32,
    w: usize,
    l: isize,
}
thread_local! {static INPUTS:RefCell<VecDeque<WindowInput>>=RefCell::new(VecDeque::new());}
unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let create = &*(lparam.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let slot = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as u32;
    if slot != 0
        && matches!(
            msg,
            WM_MOUSEMOVE
                | WM_LBUTTONDOWN
                | WM_LBUTTONUP
                | WM_RBUTTONDOWN
                | WM_RBUTTONUP
                | WM_MOUSEWHEEL
                | WM_MOUSEHWHEEL
                | WM_MOUSELEAVE
                | WM_CAPTURECHANGED
                | WM_CANCELMODE
                | WM_KEYDOWN
                | WM_KILLFOCUS
                | WM_SETFOCUS
                | WM_CLOSE
                | WM_CONTEXTMENU
                | WM_DISPLAYCHANGE
                | WM_DPICHANGED
                | TRAY
        )
    {
        INPUTS.with(|q| {
            q.borrow_mut().push_back(WindowInput {
                slot,
                hwnd: hwnd.0 as usize,
                msg,
                w: wparam.0,
                l: lparam.0,
            })
        });
        let _ = PostThreadMessageW(GetCurrentThreadId(), WAKE, WPARAM(0), LPARAM(0));
        return LRESULT(0);
    }
    if msg == WM_ERASEBKGND {
        return LRESULT(1);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}
fn lo(v: isize) -> i32 {
    (v as u16 as i16) as i32
}
fn hi(v: isize) -> i32 {
    ((v as usize >> 16) as u16 as i16) as i32
}
fn xy(hwnd: HWND, msg: u32, l: isize) -> Option<(i32, i32)> {
    let mut p = POINT { x: lo(l), y: hi(l) };
    if matches!(msg, WM_MOUSEWHEEL | WM_MOUSEHWHEEL | WM_CONTEXTMENU)
        && !unsafe { ScreenToClient(hwnd, &mut p) }.as_bool()
    {
        return None;
    }
    Some((p.x, p.y))
}
struct NativePanel {
    hwnd: HWND,
    model: PanelModel,
    frame: Option<Frame>,
    hover: Option<Action>,
    gesture: GestureState,
    pressed: Option<Action>,
    press_xy: (i32, i32),
    keyboard: Option<usize>,
    editor_drag: Option<(usize, f32, f32)>,
    tab_drag: bool,
    manual_open: bool,
    manual_fold_hold: bool,
    outside_since: Option<Instant>,
    dirty: bool,
    status: Option<String>,
    hover_since: Instant,
    buttons: u8,
    digits: String,
    step_time: Instant,
}
impl NativePanel {
    fn saved_preferences(&self) -> Value {
        let mut prefs = self.model.preferences();
        if self.model.auto_fold {
            prefs["open"] = json!(self.manual_open);
        }
        prefs
    }
    fn selected_opacity(&mut self) -> &mut u8 {
        match self.model.opacity_target {
            OpacityTarget::Body => &mut self.model.opacity,
            OpacityTarget::Arrow => &mut self.model.arrow_opacity,
        }
    }
    fn hit(&self, x: i32, y: i32) -> Option<Action> {
        self.frame
            .as_ref()?
            .hits
            .iter()
            .rev()
            .find(|h| h.rect.contains(x, y))
            .map(|h| h.action.clone())
    }
    fn hover_hit(&self, x: i32, y: i32) -> Option<Action> {
        self.hit(x, y).or_else(|| {
            self.frame
                .as_ref()
                .filter(|f| f.panel_rect.contains(x, y))
                .map(|_| Action::ScrollArea)
        })
    }
    fn center(&self, a: &Option<Action>, x: i32, y: i32) -> bool {
        let Some(Action::Tile(_)) = a else {
            return false;
        };
        let Some(r) = self
            .frame
            .as_ref()
            .and_then(|f| f.hits.iter().find(|h| Some(&h.action) == a.as_ref()))
            .map(|h| h.rect)
        else {
            return false;
        };
        let radius = (r.w.min(r.h) as f64 / 2. - 7. * r.w as f64 / 48.).max(0.);
        ((x as f64 - r.x as f64 - r.w as f64 / 2.).powi(2)
            + (y as f64 - r.y as f64 - r.h as f64 / 2.).powi(2))
        .sqrt()
            <= radius
    }
    fn target(&self, a: &Option<Action>) -> Target {
        match a {
            Some(Action::Tile(i)) => {
                match self.model.tiles.get(*i).and_then(|t| t.source.as_deref()) {
                    Some(s) if crate::model::brightness_slot(s).is_some() => {
                        Target::Brightness(crate::model::brightness_slot(s).unwrap().to_string())
                    }
                    Some(s) => Target::Audio(s.into()),
                    None => Target::Other,
                }
            }
            Some(Action::Opacity) => Target::Opacity,
            _ => Target::Other,
        }
    }
}
struct App {
    options: Options,
    profile: Profile,
    displays: Vec<DisplayInfo>,
    runtime: Runtime,
    panels: BTreeMap<u32, NativePanel>,
    instance: HINSTANCE,
    class: PCWSTR,
    devices: Devices,
    receiver: Receiver<HostEvent>,
    seen_audio: bool,
    seen_brightness: bool,
    started: Instant,
    topology_check: Instant,
    tray: Option<HWND>,
    exit: bool,
    cue_count: u64,
    feedback: crate::feedback::Feedback,
    login: Option<crate::login::Login>,
}
impl App {
    fn primary(&self) -> u32 {
        self.displays
            .iter()
            .find(|d| d.primary)
            .or(self.displays.first())
            .and_then(|d| self.profile.display_slots.get(&d.id))
            .copied()
            .unwrap_or(1)
    }
    fn display(&self, slot: u32) -> Option<&DisplayInfo> {
        self.displays
            .iter()
            .find(|d| self.profile.display_slots.get(&d.id) == Some(&slot))
    }
    fn preferences(&mut self) {
        let p = &self.profile.widget_state["privateContent"];
        self.runtime.display_slots = self.profile.display_slots.clone();
        self.runtime.displays = self.displays.clone();
        self.runtime.audio_wheel_step =
            p["audioWheelStep"].as_u64().unwrap_or(25).clamp(1, 100) as u8;
        self.runtime.brightness_wheel_step = p["brightnessWheelStep"]
            .as_u64()
            .unwrap_or(25)
            .clamp(1, 100) as u8;
        self.runtime.volume_feedback_enabled =
            p["volumeFeedbackEnabled"].as_bool().unwrap_or(false);
        self.runtime.brightness_links = p["brightnessLinks"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|g| {
                        g.as_array().map(|s| {
                            s.iter()
                                .filter_map(|n| n.as_u64().and_then(|n| u32::try_from(n).ok()))
                                .collect()
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.runtime.present_slots = self
            .displays
            .iter()
            .filter_map(|d| self.profile.display_slots.get(&d.id).copied())
            .filter(|s| {
                self.profile
                    .monitor_setting(*s)
                    .is_some_and(|v| v["present"].as_bool() == Some(true))
            })
            .collect();
        self.feedback
            .set_enabled(self.runtime.volume_feedback_enabled);
        self.runtime.cue_available = self.feedback.available();
    }
    fn reconcile(&mut self) -> Result<(), String> {
        self.preferences();
        let mut want = self.runtime.present_slots.clone();
        if want.is_empty() {
            want.insert(self.primary());
        }
        for &s in &want {
            if !self.panels.contains_key(&s) {
                let hwnd =
                    platform::create_window(self.instance, self.class, s, self.options.offscreen)?;
                self.panels.insert(
                    s,
                    NativePanel {
                        hwnd,
                        model: {
                            let mut model = PanelModel::from_profile(s, &self.profile);
                            model.present = self.runtime.present_slots.contains(&s);
                            model
                        },
                        frame: None,
                        hover: None,
                        gesture: GestureState::default(),
                        pressed: None,
                        press_xy: (0, 0),
                        keyboard: None,
                        editor_drag: None,
                        tab_drag: false,
                        manual_open: self
                            .profile
                            .monitor_setting(s)
                            .and_then(|v| v["open"].as_bool())
                            .unwrap_or(true),
                        manual_fold_hold: false,
                        outside_since: None,
                        dirty: true,
                        status: None,
                        hover_since: Instant::now(),
                        buttons: 0,
                        digits: String::new(),
                        step_time: Instant::now(),
                    },
                );
            }
        }
        for (&s, p) in self.panels.iter_mut() {
            if want.contains(&s) {
                let present = self.runtime.present_slots.contains(&s);
                if p.model.present != present {
                    p.model.present = present;
                    p.model.open = present
                        && self
                            .profile
                            .monitor_setting(s)
                            .and_then(|v| v["open"].as_bool())
                            .unwrap_or(true);
                    p.manual_open = p.model.open;
                    p.manual_fold_hold = false;
                    p.outside_since = None;
                    p.model.view = View::Mixer;
                    p.dirty = true;
                }
            }
        }
        let remove: Vec<_> = self
            .panels
            .keys()
            .filter(|s| !want.contains(s))
            .copied()
            .collect();
        for s in remove {
            if let Some(p) = self.panels.remove(&s) {
                if self.tray == Some(p.hwnd) {
                    self.remove_tray();
                }
                if !self.options.offscreen || self.options.test {
                    platform::hide_tooltip();
                }
                unsafe {
                    let _ = DestroyWindow(p.hwnd);
                }
            }
        }
        if !self.options.offscreen && self.tray.is_none() {
            self.add_tray()?;
        }
        self.dirty_all();
        Ok(())
    }
    fn dirty_all(&mut self) {
        for p in self.panels.values_mut() {
            p.dirty = true;
        }
    }
    fn error(&mut self, slot: Option<u32>, message: String) {
        for (&s, p) in self.panels.iter_mut() {
            if slot.is_none() || slot == Some(s) {
                p.status = Some(message.clone());
                p.dirty = true;
            }
        }
    }
    fn save(&mut self, slot: u32, manage: bool, other: Option<(u32, Value)>) -> Result<(), String> {
        let mut monitors = serde_json::Map::new();
        monitors.insert(
            slot.to_string(),
            self.panels
                .get(&slot)
                .ok_or("Panel unavailable")?
                .saved_preferences(),
        );
        if let Some((s, p)) = other.as_ref() {
            monitors.insert(s.to_string(), p.clone());
        }
        let state = json!({"privateContent":{"monitors":monitors,"audioWheelStep":self.runtime.audio_wheel_step,"brightnessWheelStep":self.runtime.brightness_wheel_step,"volumeFeedbackEnabled":self.runtime.volume_feedback_enabled,"brightnessLinks":self.runtime.brightness_links}});
        let mut next = self.profile.clone();
        next.merge_widget_state(slot, &state, manage)?;
        if manage {
            if let Some((other_slot, prefs)) = other {
                if prefs["present"] == true {
                    next.merge_widget_state(
                        other_slot,
                        &json!({"privateContent":{"monitors":{other_slot.to_string():prefs}}}),
                        true,
                    )?;
                }
            }
        }
        next.save(&self.options.root)?;
        self.profile = next;
        self.preferences();
        Ok(())
    }
    fn set_monitor(&mut self, origin: u32, slot: u32) -> Result<(), String> {
        if self.display(slot).is_none() {
            return Err("Monitor disconnected.".into());
        }
        let occupied = self.runtime.present_slots.contains(&slot);
        let mut prefs = if let Some(p) = self.panels.get(&slot) {
            p.saved_preferences()
        } else if let Some(v) = self.profile.monitor_setting(slot) {
            v.clone()
        } else {
            self.panels
                .get(&origin)
                .ok_or("Panel gone")?
                .saved_preferences()
        };
        prefs["present"] = json!(!occupied);
        if !occupied {
            prefs["open"] = json!(true);
        }
        if origin == slot {
            let p = self.panels.get_mut(&origin).unwrap();
            p.model.present = !occupied;
            p.model.open = !occupied;
            p.manual_open = p.model.open;
            p.manual_fold_hold = false;
            p.outside_since = None;
            p.model.view = View::Mixer;
            self.save(origin, true, None)?;
        } else {
            self.save(origin, true, Some((slot, prefs)))?;
            if let Some(p) = self.panels.get_mut(&origin) {
                p.model.view = View::Settings;
                p.dirty = true;
            }
        }
        self.reconcile()
    }
    fn source_entry(&self, s: &str) -> Option<&Value> {
        self.runtime
            .audio
            .iter()
            .find(|v| v["id"].as_str() == Some(s))
    }
    fn allow(&self) -> Result<(), String> {
        if self.exit || self.options.read_only {
            Err("Device changes unavailable.".into())
        } else {
            Ok(())
        }
    }
    fn audio_adjust(&self, slot: u32, source: String, delta: f64) -> Result<(), String> {
        self.allow()?;
        if !self
            .source_entry(&source)
            .is_some_and(|v| v["enabled"] == true)
        {
            return Err("Audio source unavailable.".into());
        }
        if delta.is_finite() && delta != 0. {
            self.devices
                .adjust_audio(slot, source, delta.clamp(-100., 100.))
        } else {
            Ok(())
        }
    }
    fn mute(&self, slot: u32, source: String) -> Result<(), String> {
        self.allow()?;
        if !self
            .source_entry(&source)
            .is_some_and(|v| v["enabled"] == true)
        {
            return Err("Audio source unavailable.".into());
        }
        self.devices.toggle_mute(slot, source)
    }
    fn brightness_adjust(
        &self,
        origin: u32,
        display: u32,
        delta: i32,
        linked: bool,
    ) -> Result<(), String> {
        self.allow()?;
        if delta == 0 {
            return Ok(());
        }
        let slots = if linked {
            self.runtime
                .brightness_links
                .iter()
                .find(|g| g.contains(&display))
                .cloned()
                .unwrap_or_else(|| vec![display])
        } else {
            vec![display]
        };
        let mut ids = Vec::new();
        for &s in &slots {
            let d = self.display(s).ok_or("Linked monitor disconnected.")?;
            if !self
                .runtime
                .brightness
                .iter()
                .any(|v| v["id"].as_str() == Some(d.id.as_str()) && v["enabled"] == true)
            {
                return Err("A selected monitor brightness is unavailable.".into());
            }
            ids.push(d.id.clone());
        }
        self.devices
            .adjust_brightness(origin, slots, ids, delta.clamp(-100, 100) as f64)
    }
    fn apply_gesture(&mut self, slot: u32, a: gesture::Action) -> Result<(), String> {
        match a {
            gesture::Action::ToggleMute(s) => self.mute(slot, s),
            gesture::Action::AdjustAudio { source, delta } => {
                self.audio_adjust(slot, source, delta)
            }
            gesture::Action::AdjustBrightness {
                display,
                delta,
                linked,
            } => self.brightness_adjust(
                slot,
                display.parse().map_err(|_| "Unknown monitor")?,
                delta,
                linked,
            ),
            gesture::Action::AdjustOpacity(delta) => {
                if let Some(p) = self.panels.get_mut(&slot) {
                    let value = p.selected_opacity();
                    let next = (*value as i32 + delta).clamp(0, 100) as u8;
                    if next == *value {
                        return Ok(());
                    }
                    *value = next;
                    p.dirty = true;
                }
                self.save(slot, false, None)
            }
        }
    }

    fn option(&mut self, slot: u32, choice: String) -> Result<(), String> {
        let canon: BTreeMap<String, String> = self
            .runtime
            .audio
            .iter()
            .filter_map(|v| Some((v["id"].as_str()?.into(), v["controlId"].as_str()?.into())))
            .collect();
        let control = |s: &str| canon.get(s).cloned().unwrap_or_else(|| s.into());
        let icon = if choice.starts_with("display:") {
            "sun".into()
        } else {
            self.source_entry(&choice)
                .and_then(|v| v["icon"].as_str())
                .unwrap_or("volume-2")
                .to_string()
        };
        let default_icons: BTreeMap<String, String> = self
            .runtime
            .audio
            .iter()
            .filter_map(|v| Some((v["id"].as_str()?.to_owned(), v["icon"].as_str()?.to_owned())))
            .collect();
        let default_icon = |id: &str| {
            default_icons
                .get(id)
                .cloned()
                .unwrap_or_else(|| crate::model::source_default_icon(id))
        };
        let mut link = None;
        {
            let p = self.panels.get_mut(&slot).ok_or("Panel unavailable")?;
            match p.model.picker {
                Picker::Add => {
                    if p.model.add_canonical(&choice, &icon, &control) {
                        p.model.set_view(View::Editor);
                    }
                }
                Picker::Source => {
                    if p.model
                        .source_with_catalog(&choice, &icon, &control, &default_icon)
                    {
                        p.model.set_view(View::Editor);
                    }
                }
                Picker::Icon => {
                    if p.model.icon(&choice) {
                        p.model.set_view(View::Editor);
                    }
                }
                Picker::Link => {
                    let a = p
                        .model
                        .tiles
                        .get(p.model.selected)
                        .and_then(|t| t.source.as_deref())
                        .and_then(crate::model::brightness_slot);
                    let b = crate::model::brightness_slot(&choice);
                    if let (Some(a), Some(b)) = (a, b) {
                        if a != b {
                            link = Some((a, b));
                        }
                    }
                }
            }
            p.dirty = true;
            p.keyboard = None;
        }
        if let Some((a, b)) = link {
            crate::model::toggle_brightness_link(&mut self.runtime.brightness_links, a, b);
            self.dirty_all();
        }
        self.save(slot, false, None)
    }
    fn activate(&mut self, slot: u32, a: Action) -> Result<(), String> {
        if let Action::Monitor(s) = a {
            return self.set_monitor(slot, s);
        }
        if let Action::Option(ref choice) = a {
            return self.option(slot, choice.clone());
        }
        if a == Action::StartAtLogin {
            let login = self
                .login
                .as_mut()
                .ok_or("Start at login is unavailable.")?;
            login.set_enabled(!login.is_enabled())?;
            self.runtime.start_at_login = login.is_enabled();
            self.dirty_all();
            return Ok(());
        }
        let (mut save, mut shared) = (false, false);
        {
            let p = self.panels.get_mut(&slot).ok_or("Panel unavailable")?;
            match a {
                Action::Tile(_) | Action::Opacity | Action::ScrollArea => {}
                Action::Tab => {
                    p.model.open = !p.model.open;
                    p.manual_open = p.model.open;
                    p.manual_fold_hold = p.model.auto_fold && !p.model.open;
                    p.outside_since = None;
                    p.model.view = View::Mixer;
                    save = true;
                }
                Action::OpacityTargetBody => p.model.opacity_target = OpacityTarget::Body,
                Action::OpacityTargetArrow => p.model.opacity_target = OpacityTarget::Arrow,
                Action::AutoFold => {
                    p.model.auto_fold = !p.model.auto_fold;
                    p.manual_open = p.model.open;
                    p.manual_fold_hold = false;
                    p.outside_since = None;
                    save = true;
                }
                Action::Settings => p.model.set_view(View::Settings),
                Action::Back => p.model.back(),
                Action::Controls => p.model.set_view(View::Controls),
                Action::Sound => {
                    self.runtime.volume_feedback_enabled = !self.runtime.volume_feedback_enabled;
                    save = true;
                    shared = true;
                }
                Action::OnTop => {
                    p.model.on_top = !p.model.on_top;
                    save = true;
                }
                Action::Edit => p.model.set_view(View::Editor),
                Action::Edges => p.model.set_view(View::Edges),
                Action::Monitors | Action::Recover => p.model.set_view(View::Monitors),
                Action::CloseMonitors => {
                    p.model.view = if p.model.present {
                        View::Settings
                    } else {
                        View::Mixer
                    }
                }
                Action::Edge(ref edge) => {
                    p.model.edge = edge.clone();
                    p.model.view = View::Settings;
                    save = true;
                }
                Action::StepAudio | Action::StepBrightness => {
                    p.keyboard = p
                        .frame
                        .as_ref()
                        .and_then(|f| f.hits.iter().position(|h| h.action == a));
                }
                Action::EditTile(i) => {
                    p.model.select(i);
                }
                Action::Add => {
                    p.model.picker = Picker::Add;
                    p.model.set_view(View::Picker);
                }
                Action::Remove => {
                    save = p.model.remove();
                }
                Action::Stack => {
                    p.model.stack();
                    save = true;
                }
                Action::Reset => {
                    p.model.reset();
                    save = true;
                }
                Action::Source => {
                    p.model.picker = Picker::Source;
                    p.model.set_view(View::Picker);
                }
                Action::Icon => {
                    p.model.picker = Picker::Icon;
                    p.model.set_view(View::Picker);
                }
                Action::Link => {
                    p.model.picker = Picker::Link;
                    p.model.set_view(View::Picker);
                }
                Action::SourceGroup(ref g) => {
                    p.model.set_source_group(g);
                }
                Action::Option(_) | Action::Monitor(_) | Action::StartAtLogin => {}
            }
            p.dirty = true;
            if !matches!(a, Action::StepAudio | Action::StepBrightness) {
                p.keyboard = None;
            }
            p.digits.clear();
            if !matches!(p.model.view, View::Editor | View::Picker) {
                p.model.scroll = 0.;
            }
        }
        if shared {
            self.feedback
                .set_enabled(self.runtime.volume_feedback_enabled);
            self.runtime.cue_available = self.feedback.available();
            self.dirty_all();
        }
        if save {
            self.save(slot, false, None)?;
        }
        Ok(())
    }
    fn step(
        &mut self,
        slot: u32,
        a: &Action,
        delta: i32,
        absolute: Option<i32>,
    ) -> Result<(), String> {
        let target = if a == &Action::StepAudio {
            &mut self.runtime.audio_wheel_step
        } else {
            &mut self.runtime.brightness_wheel_step
        };
        *target = absolute.unwrap_or(*target as i32 + delta).clamp(1, 100) as u8;
        self.dirty_all();
        self.save(slot, false, None)
    }
    fn drag_tab(&mut self, slot: u32, x: i32, y: i32) -> Result<(), String> {
        let d = self.display(slot).ok_or("Monitor disconnected")?.clone();
        let p = self.panels.get_mut(&slot).ok_or("Panel unavailable")?;
        let mut r = RECT::default();
        unsafe { GetWindowRect(p.hwnd, &mut r) }.map_err(|e| e.to_string())?;
        let mut point = POINT {
            x: r.left + x,
            y: r.top + y,
        };
        if !self.options.offscreen {
            unsafe { GetCursorPos(&mut point) }.map_err(|e| e.to_string())?;
        } else if self.options.mock && self.options.test {
            // Isolated WM_MOUSEMOVE fixture maps local client motion onto the
            // same virtual physical monitor geometry, without moving the real cursor.
            let f = p.frame.as_ref().ok_or("No panel frame")?;
            let (vx, vy) = platform::window_position(
                &d,
                &p.model.edge,
                p.model.offset,
                f.width,
                f.height,
                false,
                slot,
            );
            point.x = vx.saturating_add(x);
            point.y = vy.saturating_add(y);
        } else {
            return Ok(());
        }
        let sx = (point.x - d.x).clamp(0, d.width.max(1));
        let sy = (point.y - d.y).clamp(0, d.height.max(1));
        let edge = [
            ("left", sx),
            ("right", d.width - sx),
            ("top", sy),
            ("bottom", d.height - sy),
        ]
        .into_iter()
        .min_by_key(|e| e.1)
        .unwrap()
        .0;
        p.model.edge = edge.into();
        p.model.offset = if matches!(edge, "left" | "right") {
            sy as f64 / d.height.max(1) as f64
        } else {
            sx as f64 / d.width.max(1) as f64
        };
        p.dirty = true;
        Ok(())
    }
    fn pointer(&mut self, e: WindowInput) -> Result<(), String> {
        let slot = e.slot;
        let dpi = self.display(slot).map(|d| d.dpi.max(1)).unwrap_or(96) as f64;
        let (mut g, mut click, mut drag, mut save_drag, mut step, mut scroll) =
            (None, None, None, false, None, None);
        {
            let Some(p) = self.panels.get_mut(&slot) else {
                return Ok(());
            };
            let Some((x, y)) = xy(p.hwnd, e.msg, e.l) else {
                return Ok(());
            };
            let a = p.hit(x, y);
            let t = p.target(&a);
            let center = p.center(&a, x, y);
            let (lx, ly) = (x as f64 * 96. / dpi, y as f64 * 96. / dpi);
            match e.msg {
                WM_MOUSEMOVE => {
                    p.keyboard = None;
                    if !self.options.offscreen {
                        let _ = platform::track_mouse_leave(p.hwnd);
                    }
                    let hover = p.hover_hit(x, y);
                    if hover != p.hover {
                        p.hover = hover;
                        p.hover_since = Instant::now();
                        p.dirty = true;
                        p.status = None;
                    }
                    p.gesture.move_to(lx, ly);
                    if let Some((i, startx, starty)) = p.editor_drag {
                        if ((x - p.press_xy.0).abs() + (y - p.press_xy.1).abs()) as f64
                            >= 4. * dpi / 96.
                        {
                            let xscale = p
                                .frame
                                .as_ref()
                                .map(|f| f.editor_x_scale)
                                .unwrap_or(dpi as f32 / 96.)
                                .max(0.1);
                            if p.model.move_tile(
                                i,
                                startx + (x - p.press_xy.0) as f32 / xscale,
                                starty + (y - p.press_xy.1) as f32 * 96. / dpi as f32,
                            ) {
                                p.dirty = true;
                            }
                        }
                    }
                    if (p.pressed == Some(Action::Tab)
                        || (p.model.view == View::Mixer && p.pressed == Some(Action::ScrollArea)))
                        && ((x - p.press_xy.0).abs() + (y - p.press_xy.1).abs()) as f64
                            >= 6. * dpi / 96.
                    {
                        p.tab_drag = true;
                    }
                    if p.tab_drag
                        && (!self.options.offscreen || self.options.mock && self.options.test)
                    {
                        if p.model.open {
                            p.hover = Some(Action::ScrollArea);
                            p.dirty = true;
                        }
                        p.outside_since = None;
                        drag = Some((x, y));
                    }
                }
                WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
                    p.keyboard = None;
                    p.hover = p.hover_hit(x, y);
                    p.hover_since = Instant::now();
                    p.buttons |= if e.msg == WM_LBUTTONDOWN { 1 } else { 2 };
                    p.status = None;
                    p.dirty = true;
                    let button = if e.msg == WM_LBUTTONDOWN {
                        MouseButton::Left
                    } else {
                        MouseButton::Right
                    };
                    p.gesture.down(button, &t, center, lx, ly);
                    if e.msg == WM_LBUTTONDOWN {
                        p.pressed = a.clone();
                        p.press_xy = (x, y);
                        p.tab_drag = false;
                        p.outside_since = None;
                        if let Some(Action::EditTile(i)) = a {
                            p.model.select(i);
                            if let Some(tile) = p.model.tiles.get(i) {
                                p.editor_drag = Some((i, tile.x, tile.y));
                            }
                        }
                    }
                    if !self.options.offscreen
                        && (matches!(
                            t,
                            Target::Audio(_) | Target::Brightness(_) | Target::Opacity
                        ) || e.msg == WM_LBUTTONDOWN)
                    {
                        unsafe {
                            SetCapture(p.hwnd);
                        }
                    }
                }
                WM_LBUTTONUP | WM_RBUTTONUP => {
                    p.buttons = (e.w & 3) as u8;
                    p.hover_since = Instant::now();
                    let button = if e.msg == WM_LBUTTONUP {
                        MouseButton::Left
                    } else {
                        MouseButton::Right
                    };
                    let release = p.gesture.up(button, &t, center, lx, ly);
                    g = release.action;
                    if e.msg == WM_LBUTTONUP {
                        let previous = p.pressed.take();
                        let moved = ((x - p.press_xy.0).abs() + (y - p.press_xy.1).abs()) as f64
                            >= 4. * dpi / 96.;
                        save_drag = p.tab_drag || p.editor_drag.is_some() && moved;
                        if !release.suppress_click && !moved && !p.tab_drag && previous == a {
                            click = a;
                        }
                        if p.tab_drag {
                            p.hover = p.hover_hit(x, y);
                        }
                        p.tab_drag = false;
                        p.editor_drag = None;
                    }
                    if !self.options.offscreen && (e.w & 3) == 0 {
                        unsafe {
                            let _ = ReleaseCapture();
                        }
                    }
                    p.dirty = true;
                }
                WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                    if p.tab_drag || p.editor_drag.is_some() {
                        return Ok(());
                    }
                    let delta = hi(e.w as isize) as f64;
                    let buttons = (e.w & 3) as u8;
                    p.buttons = buttons;
                    p.hover_since = Instant::now();
                    let ctrl = e.w & 8 != 0
                        || (!self.options.offscreen
                            && unsafe {
                                GetKeyState(VK_LWIN.0 as i32) < 0
                                    || GetKeyState(VK_RWIN.0 as i32) < 0
                            });
                    p.hover = p.hover_hit(x, y);
                    p.dirty = true;
                    g = p.gesture.wheel(
                        &t,
                        delta,
                        buttons,
                        ctrl,
                        e.msg == WM_MOUSEHWHEEL,
                        self.runtime.audio_wheel_step,
                        self.runtime.brightness_wheel_step,
                    );
                    if g.is_none() && e.msg == WM_MOUSEWHEEL && !ctrl && delta != 0. {
                        if let Some(s @ (Action::StepAudio | Action::StepBrightness)) = a {
                            step = Some((s, delta.signum() as i32));
                        } else if p.frame.as_ref().is_some_and(|f| f.scroll_max > 0.) {
                            scroll = Some(delta);
                        }
                    }
                }
                WM_MOUSELEAVE => {
                    p.hover = None;
                    p.hover_since = Instant::now();
                    p.status = None;
                    p.gesture.leave();
                    p.dirty = true;
                }
                WM_CAPTURECHANGED => {
                    p.buttons = 0;
                    p.gesture.capture_lost();
                    p.pressed = None;
                    p.editor_drag = None;
                    p.tab_drag = false;
                }
                WM_CANCELMODE | WM_KILLFOCUS => {
                    p.buttons = 0;
                    p.status = None;
                    p.gesture.cancel();
                    p.pressed = None;
                    p.editor_drag = None;
                    p.tab_drag = false;
                    p.keyboard = None;
                    p.hover = None;
                    p.dirty = true;
                }
                _ => {}
            }
        }
        if let Some((x, y)) = drag {
            self.drag_tab(slot, x, y)?;
        }
        if let Some(delta) = scroll {
            if let Some(p) = self.panels.get_mut(&slot) {
                let max = p.frame.as_ref().map(|f| f.scroll_max).unwrap_or(0.);
                p.model.scroll = (p.model.scroll - delta as f32 / 3.).clamp(0., max.max(0.));
                p.dirty = true;
            }
        }
        if let Some((a, d)) = step {
            self.step(slot, &a, d, None)?;
        }
        if let Some(a) = g {
            self.apply_gesture(slot, a)?;
        }
        if let Some(a) = click {
            self.activate(slot, a)?;
        }
        if save_drag {
            self.save(slot, false, None)?;
        }
        Ok(())
    }
    fn keyboard(&mut self, slot: u32, key: usize) -> Result<(), String> {
        let (a, selected, view) = {
            let Some(p) = self.panels.get_mut(&slot) else {
                return Ok(());
            };
            let actions = p
                .frame
                .as_ref()
                .map(|f| f.hits.iter().map(|h| h.action.clone()).collect::<Vec<_>>())
                .unwrap_or_default();
            if key == 9 && !actions.is_empty() {
                let backwards =
                    !self.options.offscreen && unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
                let i = match p.keyboard {
                    None => {
                        if backwards {
                            actions.len() - 1
                        } else {
                            0
                        }
                    }
                    Some(i) => {
                        if backwards {
                            (i + actions.len() - 1) % actions.len()
                        } else {
                            (i + 1) % actions.len()
                        }
                    }
                };
                p.keyboard = Some(i);
                p.hover = Some(actions[i].clone());
                p.hover_since = Instant::now();
                p.dirty = true;
                return Ok(());
            }
            (
                p.keyboard
                    .and_then(|i| actions.get(i).cloned())
                    .or_else(|| p.hover.clone()),
                p.model.selected,
                p.model.view,
            )
        };
        if key == 27 {
            if view == View::Mixer {
                return self.activate(slot, Action::Tab);
            }
            return self.activate(
                slot,
                if view == View::Monitors {
                    Action::CloseMonitors
                } else {
                    Action::Back
                },
            );
        }
        let Some(a) = a else {
            return Ok(());
        };
        if key == 13 || key == 32 {
            if let Action::Tile(i) = a {
                if let Some(s) = self.panels[&slot]
                    .model
                    .tiles
                    .get(i)
                    .and_then(|t| t.source.clone())
                {
                    if !s.starts_with("display:") {
                        return self.mute(slot, s);
                    }
                }
                return Ok(());
            }
            return self.activate(slot, a);
        }
        let dir = match key {
            37 | 40 => -1,
            38 | 39 => 1,
            _ => 0,
        };
        let home = key == 36;
        let end = key == 35;
        if matches!(a, Action::StepAudio | Action::StepBrightness) {
            if (48..=57).contains(&key) || (96..=105).contains(&key) {
                let digit = if key >= 96 { key - 96 } else { key - 48 };
                let value = {
                    let p = self.panels.get_mut(&slot).unwrap();
                    if p.step_time.elapsed() > Duration::from_secs(2) || p.digits.len() >= 3 {
                        p.digits.clear();
                    }
                    p.step_time = Instant::now();
                    p.digits.push(char::from_digit(digit as u32, 10).unwrap());
                    p.digits.parse::<i32>().unwrap_or(25)
                };
                return self.step(slot, &a, 0, Some(value));
            }
            if dir != 0 || home || end {
                return self.step(
                    slot,
                    &a,
                    dir,
                    if home {
                        Some(1)
                    } else if end {
                        Some(100)
                    } else {
                        None
                    },
                );
            }
        }
        if dir == 0 && !home && !end {
            return Ok(());
        }
        match a {
            Action::Tile(i) => {
                if let Some(s) = self.panels[&slot]
                    .model
                    .tiles
                    .get(i)
                    .and_then(|t| t.source.clone())
                {
                    if let Some(display) = crate::model::brightness_slot(&s) {
                        self.brightness_adjust(
                            slot,
                            display,
                            if home {
                                -100
                            } else if end {
                                100
                            } else {
                                dir * 5
                            },
                            false,
                        )
                    } else if dir != 0 {
                        self.audio_adjust(slot, s, dir as f64 * 5.)
                    } else {
                        Ok(())
                    }
                } else {
                    Ok(())
                }
            }
            Action::Opacity => {
                let p = self.panels.get_mut(&slot).unwrap();
                let value = p.selected_opacity();
                let next = if home {
                    0
                } else if end {
                    100
                } else {
                    (*value as i32 + dir).clamp(0, 100) as u8
                };
                if *value == next {
                    return Ok(());
                }
                *value = next;
                p.dirty = true;
                self.save(slot, false, None)
            }
            Action::EditTile(_) => {
                let p = self.panels.get_mut(&slot).unwrap();
                if let Some(t) = p.model.tiles.get(selected) {
                    let (mut x, mut y) = (t.x, t.y);
                    match key {
                        37 => x -= 8.,
                        39 => x += 8.,
                        38 => y -= 8.,
                        40 => y += 8.,
                        _ => {}
                    }
                    p.model.move_tile(selected, x, y);
                    p.dirty = true;
                }
                self.save(slot, false, None)
            }
            _ => Ok(()),
        }
    }

    fn tray_data(&self, hwnd: HWND) -> NOTIFYICONDATAW {
        let mut d = NOTIFYICONDATAW::default();
        d.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        d.hWnd = hwnd;
        d.uID = 1;
        d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        d.uCallbackMessage = TRAY;
        d.hIcon = unsafe { LoadIconW(Some(self.instance), PCWSTR(1usize as *const u16)) }
            .or_else(|_| unsafe { LoadIconW(None, IDI_APPLICATION) })
            .unwrap_or_default();
        let tip: Vec<u16> = "Floating GoXLR Panel".encode_utf16().collect();
        d.szTip[..tip.len()].copy_from_slice(&tip);
        d
    }
    fn add_tray(&mut self) -> Result<(), String> {
        let hwnd = self.panels.values().next().ok_or("No panel")?.hwnd;
        if unsafe { Shell_NotifyIconW(NIM_ADD, &self.tray_data(hwnd)) }.as_bool() {
            self.tray = Some(hwnd);
            Ok(())
        } else {
            Err("Could not create tray control.".into())
        }
    }
    fn remove_tray(&mut self) {
        if let Some(hwnd) = self.tray.take() {
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &self.tray_data(hwnd));
            }
        }
    }
    fn tray_menu(&mut self, slot: u32) -> Result<(), String> {
        let hwnd = self.panels.get(&slot).ok_or("No panel")?.hwnd;
        unsafe {
            let menu = CreatePopupMenu().map_err(|e| e.to_string())?;
            let result = (|| {
                AppendMenuW(menu, MF_STRING, 1, w!("Open primary mixer"))
                    .map_err(|e| e.to_string())?;
                AppendMenuW(menu, MF_STRING, 2, w!("Exit Floating GoXLR Panel"))
                    .map_err(|e| e.to_string())?;
                let mut pt = POINT::default();
                GetCursorPos(&mut pt).map_err(|e| e.to_string())?;
                let _ = SetForegroundWindow(hwnd);
                let cmd = TrackPopupMenu(
                    menu,
                    TPM_RETURNCMD | TPM_RIGHTBUTTON,
                    pt.x,
                    pt.y,
                    None,
                    hwnd,
                    None,
                )
                .0;
                Ok::<i32, String>(cmd)
            })();
            let _ = DestroyMenu(menu);
            match result? {
                1 => {
                    let s = self.primary();
                    if self.runtime.present_slots.contains(&s) {
                        if let Some(p) = self.panels.get_mut(&s) {
                            p.model.open = true;
                            p.manual_open = true;
                            p.manual_fold_hold = false;
                            p.outside_since = None;
                            p.model.view = View::Mixer;
                            p.dirty = true;
                        }
                        self.save(s, false, None)?;
                    } else {
                        self.set_monitor(slot, s)?;
                    }
                }
                2 => self.exit = true,
                _ => {}
            }
        }
        Ok(())
    }
    fn input(&mut self, e: WindowInput) -> Result<(), String> {
        if self.exit
            || self
                .panels
                .get(&e.slot)
                .is_none_or(|p| p.hwnd.0 as usize != e.hwnd)
        {
            return Ok(());
        }
        match e.msg {
            WM_CLOSE => {
                self.exit = true;
                Ok(())
            }
            WM_KEYDOWN => {
                if (e.w == 13 || e.w == 32) && (e.l & (1 << 30)) != 0 {
                    return Ok(());
                }
                if !self.options.offscreen
                    && unsafe {
                        [VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN]
                            .into_iter()
                            .any(|v| GetKeyState(v.0 as i32) < 0)
                    }
                {
                    return Ok(());
                }
                self.keyboard(e.slot, e.w)
            }
            WM_DISPLAYCHANGE | WM_DPICHANGED => {
                self.topology_check = Instant::now() - Duration::from_secs(10);
                self.topology()
            }
            TRAY => {
                if e.l as u32 == WM_RBUTTONUP {
                    self.tray_menu(e.slot)
                } else {
                    Ok(())
                }
            }
            WM_CONTEXTMENU | WM_SETFOCUS => Ok(()),
            _ => self.pointer(e),
        }
    }
    fn process_device(&mut self, event: HostEvent) {
        match event {
            HostEvent::Audio(u) => {
                self.seen_audio = true;
                if self.runtime.audio != u.entries {
                    self.runtime.audio = u.entries;
                    self.dirty_all();
                }
                if let Some(e) = u.error {
                    self.error(u.origin, e);
                }
                if self.runtime.volume_feedback_enabled {
                    if let Some((before, after)) = u.feedback {
                        self.runtime.cue_available = self.feedback.available();
                        if self.runtime.cue_available && before != after && after > 0. {
                            self.cue_count += 1;
                        }
                        if !self.options.mock && !self.options.offscreen && !self.options.read_only
                        {
                            self.feedback.play(before, after);
                        }
                        self.dirty_all();
                    }
                }
            }
            HostEvent::Brightness(u) => {
                self.seen_brightness = true;
                if self.runtime.brightness != u.entries {
                    self.runtime.brightness = u.entries;
                    self.dirty_all();
                }
                if let Some(e) = u.error {
                    self.error(u.origin, e);
                }
            }
        }
    }
    fn topology(&mut self) -> Result<(), String> {
        if self.options.mock || self.topology_check.elapsed() < Duration::from_secs(8) {
            return Ok(());
        }
        self.topology_check = Instant::now();
        let next = discover_displays()?;
        let sig = |a: &[DisplayInfo]| {
            a.iter()
                .map(|d| (d.id.clone(), d.x, d.y, d.width, d.height, d.dpi, d.primary))
                .collect::<BTreeSet<_>>()
        };
        if !next.is_empty() && sig(&next) != sig(&self.displays) {
            self.profile.assign_slots(&next)?;
            self.profile.save(&self.options.root)?;
            self.displays = next;
            for p in self.panels.values_mut() {
                p.model.update_display_slots(&self.profile);
            }
            self.reconcile()?;
        }
        Ok(())
    }
    fn render_dirty(&mut self) -> Result<(), String> {
        let dirty: Vec<_> = self
            .panels
            .iter()
            .filter(|(_, p)| p.dirty)
            .map(|(&s, _)| s)
            .collect();
        for s in dirty.iter().copied() {
            let display = self.display(s).ok_or("Monitor disconnected")?.clone();
            let p = self.panels.get_mut(&s).ok_or("Panel gone")?;
            self.runtime.active_slot = if p.keyboard.is_some() { Some(s) } else { None };
            self.runtime.status = p.status.clone();
            let frame = render::render(&p.model, &self.runtime, p.hover.as_ref(), display.dpi)?;
            let (x, y) = platform::window_position(
                &display,
                &p.model.edge,
                p.model.offset,
                frame.width,
                frame.height,
                self.options.offscreen,
                s,
            );
            platform::present(
                p.hwnd,
                x,
                y,
                frame.width,
                frame.height,
                &frame.pixels,
                p.model.on_top,
            )?;
            if self.options.test {
                let _ = fs::write(
                    self.options.root.join(format!("mock-frame-{s}.bgra")),
                    &frame.pixels,
                );
            }
            p.frame = Some(frame);
            p.dirty = false;
        }
        if self.options.test && !dirty.is_empty() {
            self.diagnostic();
        }
        Ok(())
    }

    /// Visibility state only. Actual zero-alpha body/arrow regions cannot
    /// receive native mouse hit messages, so reuse the existing 250ms timer.
    /// No synthetic clicks, device changes, activation or global input hooks.
    fn poll_hover_state(&mut self) {
        if !self.panels.values().any(|p| {
            p.model.present
                && (p.model.auto_fold
                    || p.model.arrow_opacity == 0
                    || p.model.open && p.model.opacity == 0)
        }) {
            return;
        }
        let test_cursor = if self.options.offscreen {
            if !(self.options.mock && self.options.test) {
                return;
            }
            let path = self.options.root.join("mock-cursor.json");
            let Ok(meta) = fs::metadata(&path) else {
                return;
            };
            if !meta.is_file() || meta.len() > 1024 {
                return;
            }
            let Ok(raw) = fs::read_to_string(path) else {
                return;
            };
            let Ok(v) = serde_json::from_str::<Value>(&raw) else {
                return;
            };
            let Some(x) = v["x"].as_i64().and_then(|n| i32::try_from(n).ok()) else {
                return;
            };
            let Some(y) = v["y"].as_i64().and_then(|n| i32::try_from(n).ok()) else {
                return;
            };
            let buttons = v["buttons"].as_u64().unwrap_or(0);
            if buttons > 7 {
                return;
            }
            Some((x, y, buttons != 0))
        } else {
            None
        };
        let external_drag = match test_cursor {
            Some((_, _, held)) => held,
            None => unsafe {
                [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON]
                    .into_iter()
                    .any(|v| GetAsyncKeyState(v.0 as i32) < 0)
            },
        };
        let now = Instant::now();
        use platform::HoverRegion::{Body, Outside, Tab};
        for p in self.panels.values_mut() {
            if !p.model.present
                || !(p.model.auto_fold
                    || p.model.arrow_opacity == 0
                    || p.model.open && p.model.opacity == 0)
            {
                continue;
            }
            if p.buttons != 0
                || p.tab_drag
                || p.editor_drag.is_some()
                || p.keyboard.is_some()
                || external_drag
            {
                p.outside_since = None;
                continue;
            }
            let Some(f) = p.frame.as_ref() else {
                continue;
            };
            let region = match test_cursor {
                Some((x, y, _)) => {
                    platform::hover_region_at(p.hwnd, &f.panel_rect, &f.tab_rect, x, y)
                }
                None => platform::hover_region_cursor(p.hwnd, &f.panel_rect, &f.tab_rect),
            };
            if region != Tab {
                p.manual_fold_hold = false;
            }
            if p.model.auto_fold && p.model.view == View::Mixer {
                if !p.model.open && region == Tab && !p.manual_fold_hold {
                    p.model.open = true;
                    p.outside_since = None;
                    p.dirty = true;
                } else if p.model.open && region == Outside {
                    // Delay bridges the gap between the side tab and body.
                    let since = p.outside_since.get_or_insert(now);
                    if now.duration_since(*since) >= Duration::from_millis(500) {
                        p.model.open = false;
                        p.outside_since = None;
                        p.dirty = true;
                    }
                } else {
                    p.outside_since = None;
                }
            } else {
                p.outside_since = None;
            }
            // Geometry only wakes the body/tab, never chooses a hardware
            // target. Genuine native movement/wheel/click resolves controls.
            let changed = match region {
                Body if p.model.open => {
                    if p.hover.is_none() || p.hover == Some(Action::Tab) {
                        p.hover = Some(Action::ScrollArea);
                        true
                    } else {
                        false
                    }
                }
                Tab => {
                    if p.hover != Some(Action::Tab) {
                        p.hover = Some(Action::Tab);
                        true
                    } else {
                        false
                    }
                }
                _ => {
                    if p.hover.is_some() {
                        p.hover = None;
                        p.status = None;
                        true
                    } else {
                        false
                    }
                }
            };
            if changed {
                p.hover_since = now;
                p.dirty = true;
            }
        }
    }

    fn update_tooltip(&self) {
        // Only isolated mock tests may exercise the true popup offscreen.
        if self.options.offscreen && !(self.options.mock && self.options.test) {
            return;
        }
        let candidate = self
            .panels
            .iter()
            .filter(|(_, p)| {
                p.buttons == 0 && p.hover_since.elapsed() >= Duration::from_millis(450)
            })
            .filter_map(|(&slot, p)| {
                let f = p.frame.as_ref()?;
                let a = p.hover.as_ref()?;
                let rect = f.hits.iter().find(|h| &h.action == a)?.rect;
                let text = p.status.as_ref().or(f.tooltip.as_ref())?;
                Some((
                    p.hwnd,
                    text,
                    rect,
                    p.hover_since,
                    self.display(slot).map(|d| d.dpi).unwrap_or(96),
                ))
            })
            .max_by_key(|v| v.3);
        if let Some((hwnd, text, rect, _, dpi)) = candidate {
            let _ = platform::tooltip(
                hwnd,
                text,
                &rect,
                dpi,
                self.runtime.dark,
                self.options.offscreen,
            );
        } else {
            platform::hide_tooltip();
        }
    }
    fn diagnostic(&self) {
        if !self.options.test {
            return;
        }
        let panels:serde_json::Map<String,Value>=self.panels.iter().filter_map(|(&s,p)|{let f=p.frame.as_ref()?;let rect=|r:&render::Rect|json!({"x":r.x,"y":r.y,"w":r.w,"h":r.h});let hits=f.hits.iter().map(|h|json!({"action":h.action,"rect":rect(&h.rect)})).collect::<Vec<_>>();Some((s.to_string(),json!({"mode":format!("{:?}",p.model.view),"open":p.model.open,"present":p.model.present,"edge":p.model.edge,"opacity":p.model.opacity,"arrowOpacity":p.model.arrow_opacity,"autoFold":p.model.auto_fold,"opacityTarget":format!("{:?}",p.model.opacity_target),"manualOpen":p.manual_open,"visibleArrowOpacity":if p.hover==Some(Action::Tab){100}else{p.model.arrow_opacity},"visibleOpacity":if p.hover.as_ref().is_some_and(|a|*a!=Action::Tab)||p.keyboard.is_some(){100}else{p.model.opacity},"width":f.width,"height":f.height,"frame":{"width":f.width,"height":f.height,"pixelPath":format!("mock-frame-{s}.bgra")},"panelRect":rect(&f.panel_rect),"tabRect":rect(&f.tab_rect),"hits":hits,"layout":p.saved_preferences(),"selected":p.model.selected,"status":p.status,"tooltip":f.tooltip,"editorBoard":f.editor_board,"editorXScale":f.editor_x_scale,"scrollMax":f.scroll_max,"hwnd":p.hwnd.0 as usize}))) }).collect();
        let tray_icon_loaded = self
            .panels
            .values()
            .next()
            .is_some_and(|p| !self.tray_data(p.hwnd).hIcon.0.is_null());
        let state = json!({"mock":self.options.mock,"trayIconLoaded":tray_icon_loaded,"startAtLogin":self.runtime.start_at_login,"displaySlots":self.profile.display_slots,"panels":panels,"audio":self.runtime.audio,"brightness":self.runtime.brightness,"brightnessLinks":self.runtime.brightness_links,"audioWheelStep":self.runtime.audio_wheel_step,"brightnessWheelStep":self.runtime.brightness_wheel_step,"volumeFeedbackEnabled":self.runtime.volume_feedback_enabled,"cueAvailable":self.runtime.cue_available,"cueCount":self.cue_count});
        let _ = fs::write(
            self.options.root.join("mock-state.json"),
            serde_json::to_vec(&state).unwrap(),
        );
    }
    fn smoke(&self) -> Option<bool> {
        if !self.options.smoke {
            return None;
        }
        let ready = self.seen_audio
            && self.seen_brightness
            && self.panels.values().all(|p| p.frame.is_some());
        if !ready && self.started.elapsed() < Duration::from_secs(30) {
            return None;
        }
        let report = json!({"ready":ready,"mock":self.options.mock,"readOnly":self.options.read_only,"windows":self.panels.len(),"audioEntries":self.runtime.audio.len(),"audioEnabled":self.runtime.audio.iter().filter(|v|v["enabled"]==true).count(),"brightnessEntries":self.runtime.brightness.len(),"brightnessEnabled":self.runtime.brightness.iter().filter(|v|v["enabled"]==true).count()});
        let _ = fs::write(
            self.options.root.join("smoke-report.json"),
            serde_json::to_vec_pretty(&report).unwrap(),
        );
        Some(ready)
    }
}
pub fn run() -> Result<(), String> {
    let options = Options::parse()?;
    let _mutex = if !options.mock && !options.read_only {
        Some(normal_mutex()?)
    } else {
        None
    };
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let mut profile = Profile::load(&options.root)?;
    let displays = if options.mock {
        devices::mock_displays()
    } else {
        discover_displays()?
    };
    if displays.is_empty() {
        return Err("No supported monitor.".into());
    }
    profile.assign_slots(&displays)?;
    if profile.widget_state["privateContent"]["monitors"]
        .as_object()
        .is_some_and(|m| m.is_empty())
    {
        let primary = displays
            .iter()
            .find(|d| d.primary)
            .ok_or("No primary monitor")?;
        let slot = profile.display_slots[&primary.id];
        profile.merge_widget_state(slot,&json!({"privateContent":{"monitors":{slot.to_string():{"present":true,"open":true,"edge":"right","offset":0.5}}}}),true)?;
    }
    profile.save(&options.root)?;
    let (instance, class) = platform::register_class(Some(wndproc))?;
    let mut msg = MSG::default();
    unsafe {
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
    }
    let (tx, receiver) = mpsc::channel();
    let proxy = HostProxy {
        tx,
        thread: unsafe { GetCurrentThreadId() },
    };
    let login_result = crate::login::Login::new(&options.root, options.mock, options.read_only);
    let login_warning = match &login_result {
        Ok(v) => v.last_error().map(str::to_owned),
        Err(e) => Some(e.clone()),
    };
    let login = login_result.ok();
    let mut runtime = Runtime::default();
    runtime.start_at_login = login.as_ref().is_some_and(|v| v.is_enabled());
    runtime.audio = devices::initial_audio(options.mock);
    runtime.brightness = devices::initial_brightness(&displays, options.mock);
    let devices = Devices::start(
        proxy,
        options.mock,
        options.read_only,
        options.root.clone(),
        displays.clone(),
    );
    let feedback = crate::feedback::Feedback::new(false, options.root.join("volume-feedback.wav"));
    let mut app = App {
        options,
        profile,
        displays,
        runtime,
        panels: BTreeMap::new(),
        instance,
        class,
        devices,
        receiver,
        seen_audio: false,
        seen_brightness: false,
        started: Instant::now(),
        topology_check: Instant::now(),
        tray: None,
        exit: false,
        cue_count: 0,
        feedback,
        login,
    };
    app.reconcile()?;
    if let Some(warning) = login_warning {
        app.error(None, format!("Startup: {warning}"));
    }
    app.render_dirty()?;
    let timer = unsafe { SetTimer(None, 0, 250, None) };
    let mut success = true;
    while !app.exit {
        let result = unsafe { GetMessageW(&mut msg, None, 0, 0) }.0;
        if result <= 0 {
            success = result == 0;
            break;
        }
        if msg.message != WAKE && msg.message != WM_TIMER {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        while !app.exit {
            let next = INPUTS.with(|q| q.borrow_mut().pop_front());
            let Some(input) = next else {
                break;
            };
            if let Err(e) = app.input(input) {
                app.error(Some(input.slot), e);
            }
        }
        if app.exit {
            break;
        }
        while let Ok(event) = app.receiver.try_recv() {
            app.process_device(event);
        }
        if let Err(e) = app.topology() {
            app.error(None, e);
        }
        if msg.message == WM_TIMER {
            app.poll_hover_state();
        }
        app.render_dirty()?;
        app.update_tooltip();
        if let Some(r) = app.smoke() {
            success = r;
            break;
        }
    }
    unsafe {
        let _ = KillTimer(None, timer);
    }
    app.devices.stop();
    app.feedback.stop();
    if !app.options.offscreen || app.options.test {
        platform::hide_tooltip();
    }
    app.remove_tray();
    for p in app.panels.values() {
        unsafe {
            let _ = DestroyWindow(p.hwnd);
        }
    }
    if success {
        Ok(())
    } else {
        Err("Native panel smoke did not complete.".into())
    }
}
