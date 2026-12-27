//! Real audio control. The browser never writes device state directly.
//! Only explicit adjust/toggle calls can send commands, to the exact source.
//! GoXLR Utility is the user's already-running local daemon. Windows endpoints
//! are opened by their opaque MMDevice IDs; the default endpoint is never used.
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;
use windows::core::{HSTRING, PWSTR, GUID};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    eCapture, eRender, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};

const GO_PORT: u16 = 14564;
const MAX_BODY: usize = 2 * 1024 * 1024;
const MAX_HEADER: usize = 16 * 1024;
const TIMEOUT: Duration = Duration::from_millis(1000);
const CONFIRM_TRIES: usize = 4;

#[derive(Clone, Copy)]
struct Internal {
    id: &'static str, api: &'static str, label: &'static str, icon: &'static str, color: &'static str,
}
const INTERNALS: [Internal; 11] = [
    Internal { id: "Game", api: "Game", label: "Game", icon: "gamepad-2", color: "var(--cyan)" },
    Internal { id: "Music", api: "Music", label: "Music", icon: "music-2", color: "var(--violet)" },
    Internal { id: "Mic", api: "Mic", label: "Microphone", icon: "mic", color: "var(--mint)" },
    Internal { id: "System", api: "System", label: "System", icon: "monitor", color: "var(--blue)" },
    Internal { id: "Chat", api: "Chat", label: "Chat", icon: "message-circle", color: "var(--rose)" },
    Internal { id: "Headphones", api: "Headphones", label: "Headphones", icon: "headphones", color: "var(--mint)" },
    Internal { id: "Console", api: "Console", label: "Console", icon: "gamepad-2", color: "var(--blue)" },
    Internal { id: "Line In", api: "LineIn", label: "Line In", icon: "audio-lines", color: "var(--cyan)" },
    Internal { id: "Sample", api: "Sample", label: "Sample", icon: "disc-3", color: "var(--violet)" },
    Internal { id: "Mic Monitor", api: "MicMonitor", label: "Mic Monitor", icon: "mic", color: "var(--rose)" },
    Internal { id: "Line Out", api: "LineOut", label: "Line Out", icon: "speaker", color: "var(--blue)" },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flow { Playback, Recording }
impl Flow {
    fn group(self) -> &'static str { if self == Flow::Playback { "playback" } else { "recording" } }
    fn prefix(self) -> &'static str { if self == Flow::Playback { "pc:out:" } else { "pc:in:" } }
    fn icon(self) -> &'static str { if self == Flow::Playback { "speaker" } else { "mic" } }
    fn color(self) -> &'static str { if self == Flow::Playback { "var(--blue)" } else { "var(--mint)" } }
}

#[derive(Clone, Copy)]
struct KnownEndpoint {
    id: &'static str, label: &'static str, flow: Flow, alias: Option<&'static str>,
    // Only known standard GoXLR endpoint names are pinned here. Other
    // active Windows endpoints use their own opaque native IDs.
    exact: Option<&'static str>,
}
const KNOWN: [KnownEndpoint; 8] = [
    KnownEndpoint { id:"pc:out:chat", label:"Chat (TC-HELICON GoXLR)", flow:Flow::Playback, alias:Some("Chat"), exact:Some("Chat (TC-HELICON GoXLR)") },
    KnownEndpoint { id:"pc:out:game", label:"Game (TC-HELICON GoXLR)", flow:Flow::Playback, alias:Some("Game"), exact:Some("Game (TC-HELICON GoXLR)") },
    KnownEndpoint { id:"pc:out:music", label:"Music (TC-HELICON GoXLR)", flow:Flow::Playback, alias:Some("Music"), exact:Some("Music (TC-HELICON GoXLR)") },
    KnownEndpoint { id:"pc:out:sample", label:"Sample (TC-HELICON GoXLR)", flow:Flow::Playback, alias:Some("Sample"), exact:Some("Sample (TC-HELICON GoXLR)") },
    KnownEndpoint { id:"pc:out:system", label:"System (TC-HELICON GoXLR)", flow:Flow::Playback, alias:Some("System"), exact:Some("System (TC-HELICON GoXLR)") },
    KnownEndpoint { id:"pc:in:broadcast", label:"Broadcast Stream Mix (TC-HELICON GoXLR)", flow:Flow::Recording, alias:None, exact:Some("Broadcast Stream Mix (TC-HELICON GoXLR)") },
    KnownEndpoint { id:"pc:in:chat-mic", label:"Chat Mic (TC-HELICON GoXLR)", flow:Flow::Recording, alias:None, exact:Some("Chat Mic (TC-HELICON GoXLR)") },
    KnownEndpoint { id:"pc:in:sample", label:"Sample (TC-HELICON GoXLR)", flow:Flow::Recording, alias:None, exact:Some("Sample (TC-HELICON GoXLR)") },
];

fn internal(source: &str) -> Option<Internal> {
    INTERNALS.iter().copied().find(|c| c.id == source)
}
fn to_pct(raw: u8) -> f64 { f64::from(raw) * 100.0 / 255.0 }
fn target_raw(raw: u8, delta: f64) -> u8 {
    ((to_pct(raw) + delta).clamp(0.0, 100.0) * 255.0 / 100.0).round() as u8
}
fn confirmed_raw(old: u8, target: u8, got: u8) -> bool {
    got == target || (target != 0 && got.abs_diff(target) <= 2 && ((target > old && got > old) || (target < old && got < old)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MuteRoute { Fader(char, bool), Cough(bool), Volume }
#[derive(Clone, Copy, Debug)]
struct GoChannel { raw: u8, route: MuteRoute, muted: bool, all_muted: bool }
#[derive(Clone, Debug)]
struct GoDevice { serial: String, profile: String, channels: HashMap<String, GoChannel> }

fn mute_details(value: &Value, state_key: &str) -> Option<(bool, bool, bool)> {
    // All uses the short-button state; other configured route-specific mutes
    // require MutedToAll to silence every output.
    let function = value.get("mute_type")?.as_str()?;
    let all = match function {
        "All" => true,
        "ToStream" | "ToVoiceChat" | "ToPhones" | "ToLineOut" | "ToStream2" | "ToStreams" => false,
        _ => return None,
    };
    let state = value.get(state_key)?.as_str()?;
    let muted = match state { "Unmuted" => false, "MutedToX" | "MutedToAll" => true, _ => return None };
    Some((all, muted, state == "MutedToAll" || (all && state == "MutedToX")))
}

fn parse_status(status: &Value, pinned: Option<&str>) -> Result<GoDevice, String> {
    let mixers = status.get("mixers").and_then(Value::as_object).ok_or("Invalid GoXLR status")?;
    let (serial, mixer) = if let Some(serial) = pinned {
        mixers.get_key_value(serial).ok_or("Selected GoXLR is disconnected")?
    } else {
        if mixers.len() != 1 { return Err("Exactly one GoXLR must be connected".into()); }
        mixers.iter().next().ok_or("No GoXLR connected")?
    };
    if serial.is_empty() { return Err("Invalid GoXLR identity".into()); }
    let profile = mixer.get("profile_name").and_then(Value::as_str).filter(|s| !s.is_empty())
        .ok_or("GoXLR profile unavailable")?.to_string();
    let volumes = mixer.get("levels").and_then(|v| v.get("volumes")).and_then(Value::as_object)
        .ok_or("GoXLR volume state unavailable")?;
    // Do not infer a software mute route if we cannot verify all fader
    // assignments. The observed Utility status always contains A-D.
    let faders = mixer.get("fader_status").and_then(Value::as_object).ok_or("GoXLR fader state unavailable")?;
    let mut routes = HashMap::new();
    let mut bad = HashSet::new();
    for fader in ['A','B','C','D'] {
        let entry = faders.get(&fader.to_string()).ok_or("GoXLR fader state incomplete")?;
        let id = entry.get("channel").and_then(Value::as_str).ok_or("GoXLR fader identity unavailable")?;
        if !INTERNALS.iter().any(|c| c.api == id) { continue; }
        if let Some((all, muted, all_muted)) = mute_details(entry, "mute_state") {
            if routes.insert(id.to_string(), (MuteRoute::Fader(fader, all), muted, all_muted)).is_some() {
                bad.insert(id.to_string());
            }
        } else { bad.insert(id.to_string()); }
    }
    if !routes.contains_key("Mic") && !bad.contains("Mic") {
        let cough = mixer.get("cough_button").ok_or("GoXLR microphone mute state unavailable")?;
        match cough.get("is_toggle").and_then(Value::as_bool) {
            Some(true) => {
                if let Some((all, muted, all_muted)) = mute_details(cough, "state") {
                    routes.insert("Mic".to_string(), (MuteRoute::Cough(all), muted, all_muted));
                } else { bad.insert("Mic".into()); }
            }
            Some(false) => {
                // A held physical cough switch is not a safe toggle.
                // Do not create a competing volume-based mute while pressed.
                if cough.get("state").and_then(Value::as_str) != Some("Unmuted") {
                    bad.insert("Mic".into());
                }
            }
            None => { bad.insert("Mic".into()); }
        }
    }
    let mut channels = HashMap::new();
    for c in INTERNALS {
        if bad.contains(c.api) { continue; }
        let Some(raw) = volumes.get(c.api).and_then(Value::as_u64).and_then(|n| u8::try_from(n).ok()) else { continue };
        let (route, muted, all_muted) = routes.get(c.api).copied().unwrap_or((MuteRoute::Volume, false, false));
        channels.insert(c.id.to_string(), GoChannel { raw, route, muted, all_muted });
    }
    Ok(GoDevice { serial: serial.to_string(), profile, channels })
}

fn request(port: u16, value: &Value) -> Result<Value, String> {
    let body = serde_json::to_vec(value).map_err(|_| "Invalid local request")?;
    let addr = SocketAddr::from(([127,0,0,1], port));
    let mut stream = TcpStream::connect_timeout(&addr, TIMEOUT).map_err(|_| "GoXLR Utility unavailable")?;
    stream.set_read_timeout(Some(TIMEOUT)).map_err(|_| "Local audio request unavailable")?;
    stream.set_write_timeout(Some(TIMEOUT)).map_err(|_| "Local audio request unavailable")?;
    stream.set_nodelay(true).ok();
    let head = format!("POST /api/command HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    stream.write_all(head.as_bytes()).and_then(|_| stream.write_all(&body)).map_err(|_| "GoXLR request not confirmed")?;
    let header = read_header(&mut stream)?;
    let text = std::str::from_utf8(&header).map_err(|_| "Invalid local HTTP response")?;
    let mut lines = text.split("\r\n");
    let status = lines.next().and_then(|line| line.split_whitespace().nth(1)).and_then(|code| code.parse::<u16>().ok());
    if status != Some(200) { return Err("GoXLR request rejected".into()); }
    let mut length = None;
    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                if length.is_some() { return Err("Invalid local HTTP length".into()); }
                length = Some(val.trim().parse::<usize>().map_err(|_| "Invalid local HTTP length")?);
            }
            if name.eq_ignore_ascii_case("transfer-encoding") && !val.trim().eq_ignore_ascii_case("identity") {
                return Err("Unsupported local HTTP transfer".into());
            }
        }
    }
    // The verified GoXLR Utility API returns a Content-Length body.
    let length = length.filter(|n| *n <= MAX_BODY).ok_or("Unbounded local HTTP response")?;
    let mut body = vec![0;length];
    stream.read_exact(&mut body).map_err(|_| "GoXLR response incomplete")?;
    serde_json::from_slice(&body).map_err(|_| "Invalid GoXLR response".into())
}

fn read_header<R: Read>(input: &mut R) -> Result<Vec<u8>, String> {
    let mut header = Vec::with_capacity(512);
    while header.len() < MAX_HEADER {
        let mut byte = [0u8];
        input.read_exact(&mut byte).map_err(|_| "Local HTTP header incomplete")?;
        header.push(byte[0]);
        if header.ends_with(b"\r\n\r\n") { return Ok(header); }
    }
    Err("Local HTTP header too large".into())
}
fn command(port: u16, serial: &str, value: Value) -> Result<(), String> {
    let response = request(port, &json!({"Command":[serial,value]}))?;
    // Do not echo daemon-provided paths/device IDs/error payloads to UI logs.
    if response == Value::String("Ok".into()) { Ok(()) } else { Err("GoXLR rejected or did not acknowledge the command".into()) }
}
fn command_volume(port: u16, serial: &str, c: Internal, raw: u8) -> Result<(), String> {
    command(port,serial,json!({"SetVolume":[c.api,raw]}))
}
fn native_mute_command(route: MuteRoute, muted: bool) -> Option<Value> {
    let state = |all| if !muted { "Unmuted" } else if all { "MutedToX" } else { "MutedToAll" };
    match route {
        MuteRoute::Fader(f,all) => Some(json!({"SetFaderMuteState":[f.to_string(),state(all)]})),
        MuteRoute::Cough(all) => Some(json!({"SetCoughMuteState":state(all)})),
        MuteRoute::Volume => None,
    }
}

#[derive(Clone, Debug)]
struct Endpoint { id: String, label: String, flow: Flow, level: Option<f64>, muted: Option<bool> }

struct CoreAudio {
    enumerator: Option<IMMDeviceEnumerator>,
    owns_com: bool,
}
impl CoreAudio {
    fn new() -> Self { Self { enumerator: None, owns_com: false } }
    fn ensure(&mut self) -> Result<&IMMDeviceEnumerator,String> {
        if self.enumerator.is_none() {
            unsafe {
                if !self.owns_com {
                    CoInitializeEx(None,COINIT_MULTITHREADED).ok().map_err(|_| "Windows audio unavailable")?;
                    self.owns_com = true;
                }
                self.enumerator = Some(CoCreateInstance(&MMDeviceEnumerator,None,CLSCTX_ALL)
                    .map_err(|_| "Windows audio enumerator unavailable")?);
            }
        }
        self.enumerator.as_ref().ok_or("Windows audio unavailable".into())
    }
    fn scan(&mut self) -> Result<Vec<Endpoint>,String> {
        let enumerator=self.ensure()?;
        let mut out=Vec::new();
        unsafe {
            for flow in [Flow::Playback,Flow::Recording] {
                let devices=enumerator.EnumAudioEndpoints(if flow==Flow::Playback{eRender}else{eCapture},DEVICE_STATE_ACTIVE)
                    .map_err(|_| "Windows audio enumeration failed")?;
                let count=devices.GetCount().map_err(|_| "Windows audio enumeration incomplete")?;
                for i in 0..count {
                    let Ok(dev)=devices.Item(i) else { continue };
                    if dev.GetState().ok()!=Some(DEVICE_STATE_ACTIVE) { continue; }
                    let (Some(id),Some(label))=(device_id(&dev),device_name(&dev)) else {continue};
                    let (level,muted)=match endpoint_volume(&dev) {
                        Ok(v)=>read_endpoint(&v).map(|(l,m)|(Some(l),Some(m))).unwrap_or((None,None)),
                        Err(_)=>(None,None),
                    };
                    out.push(Endpoint{id,label,flow,level,muted});
                }
            }
        }
        Ok(out)
    }
    fn open(&mut self, id:&str)->Result<IAudioEndpointVolume,String> {
        let enumerator=self.ensure()?;
        unsafe {
            let dev=enumerator.GetDevice(&HSTRING::from(id)).map_err(|_| "Selected Windows endpoint disconnected")?;
            if dev.GetState().ok()!=Some(DEVICE_STATE_ACTIVE) {return Err("Selected Windows endpoint is inactive".into());}
            if device_id(&dev).as_deref()!=Some(id) {return Err("Windows endpoint identity changed".into());}
            endpoint_volume(&dev)
        }
    }
}
impl Drop for CoreAudio {
    fn drop(&mut self) { self.enumerator.take(); if self.owns_com { unsafe{CoUninitialize()} } }
}
unsafe fn take_pwstr(p:PWSTR)->Option<String>{
    if p.is_null(){return None}
    let s=unsafe{p.to_string().ok()};
    unsafe{CoTaskMemFree(Some(p.0.cast()))};
    s.filter(|s| !s.is_empty())
}
unsafe fn device_id(d:&IMMDevice)->Option<String>{ unsafe{take_pwstr(d.GetId().ok()?)} }
unsafe fn device_name(d:&IMMDevice)->Option<String>{
    unsafe {
        let store=d.OpenPropertyStore(STGM_READ).ok()?;
        let mut value=store.GetValue(&PKEY_Device_FriendlyName).ok()?;
        let name=PropVariantToStringAlloc(&value).ok().and_then(|p|take_pwstr(p));
        let _=PropVariantClear(&mut value);
        name
    }
}
unsafe fn endpoint_volume(d:&IMMDevice)->Result<IAudioEndpointVolume,String>{
    unsafe{d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL,None).map_err(|_| "Endpoint volume unavailable".into())}
}
fn read_endpoint(v:&IAudioEndpointVolume)->Result<(f64,bool),String>{
    let scalar=unsafe{v.GetMasterVolumeLevelScalar()}.map_err(|_| "Windows endpoint volume unavailable")?;
    if !scalar.is_finite() || !(0.0..=1.0).contains(&scalar) {return Err("Invalid endpoint volume".into());}
    let muted=unsafe{v.GetMute()}.map_err(|_| "Windows endpoint mute unavailable")?.as_bool();
    Ok((f64::from(scalar)*100.0,muted))
}
const EVENT_CONTEXT: GUID = GUID::from_u128(0xac93a1db_2c72_447e_b9f8_9274c34187a2);
trait EndpointVolumeOps {
    fn read_level(&self)->Result<(f64,bool),String>;
    fn set_level(&self,level:f64)->Result<(),String>;
    fn set_muted(&self,muted:bool)->Result<(),String>;
}
impl EndpointVolumeOps for IAudioEndpointVolume{
    fn read_level(&self)->Result<(f64,bool),String>{read_endpoint(self)}
    fn set_level(&self,level:f64)->Result<(),String>{
        unsafe{self.SetMasterVolumeLevelScalar((level/100.0) as f32,&EVENT_CONTEXT)}
            .map_err(|_|"Windows endpoint could not confirm volume change".into())
    }
    fn set_muted(&self,muted:bool)->Result<(),String>{
        unsafe{self.SetMute(muted,&EVENT_CONTEXT)}.map_err(|_|"Windows endpoint could not confirm mute change".into())
    }
}
fn adjust_endpoint(endpoint:&impl EndpointVolumeOps,delta:f64)->Result<Option<(f64,f64)>,String>{
    let (old,muted)=endpoint.read_level()?;
    let target=(old+delta).clamp(0.0,100.0);
    if (old-target).abs()<=0.001{return Ok(None)}
    endpoint.set_level(target)?;
    let (got,after_mute)=endpoint.read_level()?;
    if after_mute!=muted || (got-target).abs()>1.0 || (target==0.0 && got>0.001) || ((got-old).abs()<=0.001 && (target-old).abs()>0.2) {
        return Err("Windows endpoint did not confirm volume change".into());
    }
    Ok(((got-old).abs()>0.001).then_some((old,got)))
}
fn toggle_endpoint(endpoint:&impl EndpointVolumeOps)->Result<(),String>{
    let (_,old)=endpoint.read_level()?;
    endpoint.set_muted(!old)?;
    if endpoint.read_level()?.1==old{return Err("Windows endpoint did not confirm mute change".into());}
    Ok(())
}

#[derive(Clone, Debug)]
struct MuteMemory { serial:String,profile:String,route:MuteRoute,restore:u8,changed:bool }
impl MuteMemory {
    fn matches(&self, d:&GoDevice,c:&GoChannel)->bool {
        self.serial==d.serial && self.profile==d.profile && self.route==c.route &&
            if c.route==MuteRoute::Volume {c.raw==0} else {c.muted}
    }
}
#[derive(Clone)]
enum Route { Go(Internal), Windows(String) }

/// Create and use exclusively on one backend thread. No startup writes.
pub struct AudioBackend {
    port:u16,
    pinned_serial:Option<String>,
    go:Option<GoDevice>,
    remembered:HashMap<String,MuteMemory>,
    core:CoreAudio,
    endpoints:Vec<Endpoint>,
    bindings:HashMap<String,String>,
    routes:HashMap<String,Route>,
    feedback:Option<(f64,f64)>,
    #[cfg(test)]
    test_endpoints:Option<Vec<Endpoint>>,
}
impl AudioBackend {
    pub fn new()->Self {
        Self{port:GO_PORT,pinned_serial:None,go:None,remembered:HashMap::new(),core:CoreAudio::new(),
            endpoints:Vec::new(),bindings:HashMap::new(),routes:HashMap::new(),feedback:None,
            #[cfg(test)] test_endpoints:None}
    }
    fn refresh_go(&mut self)->Result<(),String>{
        let next=request(self.port,&json!("GetStatus")).and_then(|response|{
            let status=response.get("Status").ok_or("No valid GoXLR status received")?;
            parse_status(status,self.pinned_serial.as_deref())
        });
        match next {
            Ok(d)=>{
                if self.pinned_serial.is_none(){self.pinned_serial=Some(d.serial.clone());}
                self.remembered.retain(|id,m|d.channels.get(id).is_some_and(|c|m.matches(&d,c)));
                self.go=Some(d);
                Ok(())
            }
            Err(e)=>{
                self.go=None;
                // Never replay a remembered restore after an unobserved
                // disconnect or profile change; explicit user control remains.
                self.remembered.clear();
                Err(e)
            }
        }
    }
    fn refresh_windows(&mut self){
        #[cfg(test)]
        if let Some(entries)=&self.test_endpoints{
            self.endpoints=entries.clone();
            return;
        }
        self.endpoints=self.core.scan().unwrap_or_default();
    }
    fn refresh_all(&mut self) {
        let _=self.refresh_go();
        self.refresh_windows();
    }
    fn go_row(&self,c:Internal)->(Option<f64>,Option<bool>,bool,Option<f64>){
        if let Some(ch)=self.go.as_ref().and_then(|d|d.channels.get(c.id)){
            let observed=Some(to_pct(ch.raw));
            if let Some(memory)=self.remembered.get(c.id){
                // The displayed restore value is logical, not a confirmed
                // hardware gain. Explicitly mark it so feedback won't play.
                return (Some(to_pct(memory.restore)),Some(true),true,observed)
            }
            (observed,Some(ch.muted),true,observed)
        } else {(None,None,false,None)}
    }
    fn catalog(&mut self)->Vec<Value>{
        self.routes.clear();
        let mut out=Vec::new();
        for c in INTERNALS {
            let (level,muted,enabled,observed)=self.go_row(c);
            if enabled {self.routes.insert(c.id.into(),Route::Go(c));}
            out.push(row(c.id,c.label,"goxlr",c.icon,c.color,c.id,"goxlr-channel",level,muted,enabled,
                !self.remembered.contains_key(c.id),observed));
        }
        let mut consumed=HashSet::new();
        for known in KNOWN {
            // Assign a semantic GoXLR key only to the unique exact active
            // endpoint on first observation. Never rebind a missing endpoint
            // to another device with the same name within this process.
            let matching:Vec<_>=self.endpoints.iter().filter(|e|e.flow==known.flow && known.exact==Some(e.label.as_str())).collect();
            for e in &matching{consumed.insert(e.id.clone());}
            if matching.len()==1 && !self.bindings.contains_key(known.id){
                self.bindings.insert(known.id.into(),matching[0].id.clone());
            }
            let entry=self.bindings.get(known.id).and_then(|id|self.endpoints.iter().find(|e|&e.id==id && e.flow==known.flow));
            if let Some(e)=entry{consumed.insert(e.id.clone());}
            let available=entry.is_some_and(|e|e.level.is_some()&&e.muted.is_some());
            if let Some(alias)=known.alias {
                let c=internal(alias).expect("static alias");
                let (level,muted,online,observed)=self.go_row(c);
                let enabled=available && matching.len()==1 && entry.is_some_and(|e|e.id==matching[0].id) && online;
                if enabled {self.routes.insert(known.id.into(),Route::Go(c));}
                out.push(row(known.id,known.label,known.flow.group(),c.icon,c.color,c.id,"goxlr-channel",
                    if enabled{level}else{None},if enabled{muted}else{None},enabled,
                    !self.remembered.contains_key(c.id),if enabled{observed}else{None}));
            }else{
                let enabled=available;
                if let Some(e)=entry.filter(|_|enabled){self.routes.insert(known.id.into(),Route::Windows(e.id.clone()));}
                let level=entry.and_then(|e|e.level);let muted=entry.and_then(|e|e.muted);
                let kind=if known.exact.is_some() && known.flow==Flow::Recording{"goxlr-feed"}else{"windows-endpoint"};
                out.push(row(known.id,known.label,known.flow.group(),known.flow.icon(),known.flow.color(),known.id,kind,
                    level,muted,enabled,true,level));
            }
        }
        // Every additional active endpoint has its own opaque actual ID,
        // never a default endpoint or a guessed alias based on its name.
        for e in &self.endpoints {
            if consumed.contains(&e.id){continue}
            let id=format!("{}device:{}",e.flow.prefix(),e.id);
            let enabled=e.level.is_some()&&e.muted.is_some();
            if enabled {self.routes.insert(id.clone(),Route::Windows(e.id.clone()));}
            out.push(row(&id,&e.label,e.flow.group(),e.flow.icon(),e.flow.color(),&id,"windows-endpoint",e.level,e.muted,enabled,true,e.level));
        }
        out
    }
    pub fn take_feedback(&mut self)->Option<(f64,f64)>{self.feedback.take()}
    pub fn snapshot(&mut self)->Result<Vec<Value>,String>{
        self.feedback=None;
        self.refresh_all();
        Ok(self.catalog())
    }
    fn route_now(&mut self,source:&str)->Result<Route,String>{
        self.refresh_all();
        let _=self.catalog();
        self.routes.get(source).cloned().ok_or("Selected audio source is unavailable".into())
    }
    fn current_go(&self,c:Internal)->Result<(GoDevice,GoChannel),String>{
        let d=self.go.as_ref().ok_or("Selected GoXLR disconnected")?;
        let ch=*d.channels.get(c.id).ok_or("Selected GoXLR channel unavailable")?;
        Ok((d.clone(),ch))
    }
    fn confirm_go(&mut self,d:&GoDevice,c:Internal,ch:GoChannel,predicate:impl Fn(GoChannel)->bool)->Result<GoChannel,String>{
        let mut last=None;
        for i in 0..CONFIRM_TRIES{
            if i>0{std::thread::sleep(Duration::from_millis(50));}
            self.refresh_go()?;
            let (actual,next)=self.current_go(c)?;
            if actual.serial!=d.serial||actual.profile!=d.profile||next.route!=ch.route {
                return Err("GoXLR target changed; refresh before retrying".into());
            }
            if predicate(next){return Ok(next)}
            last=Some(next);
        }
        let _=last;
        Err("GoXLR did not confirm the requested change; refresh before retrying".into())
    }
    fn adjust_go(&mut self,c:Internal,delta:f64)->Result<Option<(f64,f64)>,String>{
        let (d,ch)=self.current_go(c)?;
        if let Some(memory)=self.remembered.get_mut(c.id){
            let old=memory.restore;
            let target=target_raw(old,delta);
            if target==old{return Ok(None)}
            memory.restore=target;memory.changed=true;
            return Ok(Some((to_pct(old),to_pct(target))))
        }
        if ch.muted {
            return Err("GoXLR channel was muted externally; unmute explicitly before adjusting its volume".into());
        }
        let target=target_raw(ch.raw,delta);
        if target==ch.raw{return Ok(None)}
        command_volume(self.port,&d.serial,c,target)?;
        // Let the daemon/physical fader settle; only its actual readback is
        // displayed, never the requested value. Motorized faders can quantize.
        let actual=self.confirm_go(&d,c,ch,|v|!v.muted && confirmed_raw(ch.raw,target,v.raw))?;
        Ok((actual.raw!=ch.raw).then_some((to_pct(ch.raw),to_pct(actual.raw))))
    }
    fn toggle_go(&mut self,c:Internal)->Result<(),String>{
        let (d,ch)=self.current_go(c)?;
        let memory=self.remembered.get(c.id).cloned();
        if ch.route==MuteRoute::Volume {
            if let Some(memory)=memory{
                if memory.restore!=ch.raw{
                    command_volume(self.port,&d.serial,c,memory.restore)?;
                    self.confirm_go(&d,c,ch,|v|v.raw==memory.restore)?;
                }
                self.remembered.remove(c.id);
                return Ok(())
            }
            if ch.raw==0{return Ok(())}
            command_volume(self.port,&d.serial,c,0)?;
            self.confirm_go(&d,c,ch,|v|v.raw==0)?;
            self.remembered.insert(c.id.into(),MuteMemory{serial:d.serial,profile:d.profile,route:ch.route,restore:ch.raw,changed:false});
            return Ok(())
        }
        if ch.muted{
            command(self.port,&d.serial,native_mute_command(ch.route,false).ok_or("Mute route unavailable")?)?;
            let unmuted=self.confirm_go(&d,c,ch,|v|!v.muted)?;
            self.remembered.remove(c.id);
            // Explicit unmute authorizes restoring the user-adjusted remembered
            // volume. Never send a nonzero volume to a still-muted GoXLR.
            if let Some(memory)=memory.filter(|m|m.changed && m.restore!=unmuted.raw){
                command_volume(self.port,&d.serial,c,memory.restore)?;
                self.confirm_go(&d,c,unmuted,|v|!v.muted && confirmed_raw(unmuted.raw,memory.restore,v.raw))?;
            }
        }else{
            command(self.port,&d.serial,native_mute_command(ch.route,true).ok_or("Mute route unavailable")?)?;
            self.confirm_go(&d,c,ch,|v|v.muted && v.all_muted)?;
            self.remembered.insert(c.id.into(),MuteMemory{serial:d.serial,profile:d.profile,route:ch.route,restore:ch.raw,changed:false});
        }
        Ok(())
    }
    pub fn adjust(&mut self, source:&str,delta:f64)->Result<Vec<Value>,String>{
        self.feedback=None;
        if !delta.is_finite() || delta.abs()>100.0 {return Err("Invalid audio adjustment".into());}
        let route=self.route_now(source)?;
        match route{
            Route::Go(c)=>{self.feedback=self.adjust_go(c,delta)?;}
            Route::Windows(id)=>{
                let endpoint=self.core.open(&id)?;
                self.feedback=adjust_endpoint(&endpoint,delta)?;
                self.refresh_windows();
            }
        }
        Ok(self.catalog())
    }
    pub fn toggle_mute(&mut self,source:&str)->Result<Vec<Value>,String>{
        self.feedback=None;
        let route=self.route_now(source)?;
        match route{
            Route::Go(c)=>self.toggle_go(c)?,
            Route::Windows(id)=>{
                let endpoint=self.core.open(&id)?;
                toggle_endpoint(&endpoint)?;
                self.refresh_windows();
            }
        }
        Ok(self.catalog())
    }
}
fn row(id:&str,label:&str,group:&str,icon:&str,color:&str,control:&str,kind:&str,level:Option<f64>,muted:Option<bool>,enabled:bool,confirmed:bool,observed:Option<f64>)->Value{
    json!({"id":id,"label":label,"group":group,"icon":icon,"color":color,"controlId":control,"kind":kind,
        "level":level,"muted":muted,"enabled":enabled,"levelConfirmed":confirmed && enabled,
        "observedLevel":observed,"error":if enabled{None}else{Some("Audio source unavailable")}})
}



#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell,RefCell};
    use std::net::TcpListener;
    use std::sync::{Arc,Mutex,atomic::{AtomicBool,Ordering}};
    use std::thread::JoinHandle;

    fn fixture_status()->Value{
        let mut volumes=serde_json::Map::new();
        for c in INTERNALS{volumes.insert(c.api.into(),json!(100));}
        json!({"mixers":{"FIXTURE":{"profile_name":"fixture-profile","levels":{"volumes":volumes},
            "fader_status":{
                "A":{"channel":"Chat","mute_type":"ToStream","mute_state":"Unmuted"},
                "B":{"channel":"Music","mute_type":"All","mute_state":"Unmuted"},
                "C":{"channel":"Game","mute_type":"All","mute_state":"Unmuted"},
                "D":{"channel":"System","mute_type":"All","mute_state":"Unmuted"}
            },
            "cough_button":{"is_toggle":true,"mute_type":"All","state":"Unmuted"}
        }}})
    }
    struct Fixture {
        status:Value,commands:Vec<Value>,restore:HashMap<String,u8>,reject:bool,ignore_volume:bool,
    }
    struct Mock {
        port:u16, state:Arc<Mutex<Fixture>>, done:Arc<AtomicBool>, thread:Option<JoinHandle<()>>,
    }
    impl Mock {
        fn start()->Self{
            let listener=TcpListener::bind(("127.0.0.1",0)).unwrap();
            let port=listener.local_addr().unwrap().port();
            assert_ne!(port,GO_PORT);
            listener.set_nonblocking(true).unwrap();
            let state=Arc::new(Mutex::new(Fixture{status:fixture_status(),commands:vec![],restore:HashMap::new(),reject:false,ignore_volume:false}));
            let done=Arc::new(AtomicBool::new(false));
            let data=state.clone();let stop=done.clone();
            let thread=std::thread::spawn(move||{
                while !stop.load(Ordering::Relaxed){
                    let mut stream=match listener.accept(){
                        Ok((stream,_))=>stream,
                        Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>{
                            std::thread::sleep(Duration::from_millis(2));continue
                        }
                        Err(_)=>break,
                    };
                    stream.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
                    let Ok(header)=read_header(&mut stream) else {continue};
                    let text=String::from_utf8_lossy(&header);
                    let Some(n)=text.lines().find_map(|line|{
                        let (k,v)=line.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length").then(||v.trim().parse::<usize>().ok()).flatten()
                    }) else {continue};
                    if n>MAX_BODY{continue}
                    let mut body=vec![0;n];if stream.read_exact(&mut body).is_err(){continue}
                    let Ok(request)=serde_json::from_slice::<Value>(&body) else {continue};
                    let response={
                        let mut f=data.lock().unwrap();
                        if request=="GetStatus"{
                            json!({"Status":f.status})
                        }else{
                            f.commands.push(request.clone());
                            if f.reject{
                                f.reject=false;
                                json!({"Error":"fixture rejection"})
                            }else if request["Command"][0]!="FIXTURE"{
                                json!({"Error":"unexpected target"})
                            }else{
                                let command=&request["Command"][1];
                                if let Some(args)=command["SetVolume"].as_array(){
                                    let channel=args[0].as_str().unwrap();
                                    let raw=args[1].as_u64().unwrap();
                                    if !f.ignore_volume{f.status["mixers"]["FIXTURE"]["levels"]["volumes"][channel]=json!(raw);}
                                    json!("Ok")
                                }else if let Some(args)=command["SetFaderMuteState"].as_array(){
                                    let fader=args[0].as_str().unwrap();let status=args[1].as_str().unwrap();
                                    let channel=f.status["mixers"]["FIXTURE"]["fader_status"][fader]["channel"].as_str().unwrap().to_string();
                                    if status=="Unmuted"{
                                        if let Some(v)=f.restore.remove(&channel){
                                            f.status["mixers"]["FIXTURE"]["levels"]["volumes"][&channel]=json!(v);
                                        }
                                    }else{
                                        let raw=f.status["mixers"]["FIXTURE"]["levels"]["volumes"][&channel].as_u64().unwrap() as u8;
                                        f.restore.insert(channel.clone(),raw);
                                        f.status["mixers"]["FIXTURE"]["levels"]["volumes"][&channel]=json!(0);
                                    }
                                    f.status["mixers"]["FIXTURE"]["fader_status"][fader]["mute_state"]=json!(status);
                                    json!("Ok")
                                }else if let Some(status)=command["SetCoughMuteState"].as_str(){
                                    f.status["mixers"]["FIXTURE"]["cough_button"]["state"]=json!(status);
                                    json!("Ok")
                                }else{json!({"Error":"unrecognized fixture command"})}
                            }
                        }
                    };
                    let bytes=serde_json::to_vec(&response).unwrap();
                    let reply=format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",bytes.len());
                    let _=stream.write_all(reply.as_bytes()).and_then(|_|stream.write_all(&bytes));
                }
            });
            Self{port,state,done,thread:Some(thread)}
        }
        fn backend(&self)->AudioBackend{
            let mut b=AudioBackend::new();b.port=self.port;
            b.test_endpoints=Some(vec![
                Endpoint{id:"fixture-render-game".into(),label:"Game (TC-HELICON GoXLR)".into(),flow:Flow::Playback,level:Some(50.0),muted:Some(false)},
                Endpoint{id:"fixture-record-sample".into(),label:"Sample (TC-HELICON GoXLR)".into(),flow:Flow::Recording,level:Some(63.0),muted:Some(false)},
            ]);
            b
        }
        fn calls(&self)->Vec<Value>{self.state.lock().unwrap().commands.clone()}
        fn raw(&self,id:&str)->u64{self.state.lock().unwrap().status["mixers"]["FIXTURE"]["levels"]["volumes"][id].as_u64().unwrap()}
    }
    impl Drop for Mock{
        fn drop(&mut self){self.done.store(true,Ordering::Relaxed);if let Some(t)=self.thread.take(){let _=t.join();}}
    }
    fn find<'a>(rows:&'a [Value],id:&str)->&'a Value {rows.iter().find(|r|r["id"]==id).unwrap()}

    #[test]
    fn public_catalog_has_only_standard_aliases_and_actual_generic_endpoints(){
        let m=Mock::start();let mut b=m.backend();
        b.test_endpoints.as_mut().unwrap().extend([
            Endpoint{id:"fixture-speakers".into(),label:"Fixture Speakers".into(),flow:Flow::Playback,level:Some(42.0),muted:Some(false)},
            Endpoint{id:"fixture-capture".into(),label:"Fixture Microphone".into(),flow:Flow::Recording,level:Some(18.0),muted:Some(true)},
        ]);
        let rows=b.snapshot().unwrap();
        assert_eq!(KNOWN.len(),8);
        assert_eq!(rows.len(),INTERNALS.len()+KNOWN.len()+2);
        assert_eq!(find(&rows,"pc:out:device:fixture-speakers")["label"],"Fixture Speakers");
        assert_eq!(find(&rows,"pc:in:device:fixture-capture")["label"],"Fixture Microphone");
        assert!(matches!(b.routes["pc:out:device:fixture-speakers"],Route::Windows(ref id) if id=="fixture-speakers"));
        assert!(matches!(b.routes["pc:in:device:fixture-capture"],Route::Windows(ref id) if id=="fixture-capture"));
        assert!(matches!(b.routes["pc:in:sample"],Route::Windows(ref id) if id=="fixture-record-sample"));
        assert_eq!(find(&rows,"pc:out:game")["controlId"],"Game");
        assert!(m.calls().is_empty());
    }

    #[test]
    fn exact_alias_writes_once_and_cue_uses_real_readback(){
        let m=Mock::start();let mut b=m.backend();
        let rows=b.snapshot().unwrap();
        assert!(m.calls().is_empty());
        assert_eq!(find(&rows,"pc:out:game")["controlId"],"Game");
        assert_eq!(find(&rows,"pc:in:sample")["controlId"],"pc:in:sample");
        assert!(matches!(b.routes["pc:in:sample"],Route::Windows(ref id) if id=="fixture-record-sample"));
        let rows=b.adjust("pc:out:game",10.0).unwrap();
        let target=target_raw(100,10.0);
        assert_eq!(m.calls(),vec![json!({"Command":["FIXTURE",{"SetVolume":["Game",target]}]})]);
        assert_eq!(find(&rows,"Game")["level"],find(&rows,"pc:out:game")["level"]);
        assert_eq!(b.take_feedback(),Some((to_pct(100),to_pct(target))));
        assert!(b.take_feedback().is_none());
        b.adjust("Game",0.0).unwrap();assert!(b.take_feedback().is_none());
        assert_eq!(m.calls().len(),1);
    }
    #[test]
    fn hardware_mute_stays_muted_on_volume_scroll(){
        let m=Mock::start();let mut b=m.backend();
        let rows=b.toggle_mute("Chat").unwrap();
        assert_eq!(m.calls(),vec![json!({"Command":["FIXTURE",{"SetFaderMuteState":["A","MutedToAll"]}]})]);
        assert_eq!(find(&rows,"Chat")["muted"],true);
        assert!(b.take_feedback().is_none());
        let rows=b.adjust("Chat",5.0).unwrap();let target=target_raw(100,5.0);
        assert_eq!(m.raw("Chat"),0);
        assert_eq!(m.calls().len(),1);
        assert_eq!(find(&rows,"Chat")["levelConfirmed"],false);
        assert_eq!(b.take_feedback(),Some((to_pct(100),to_pct(target))));
        let rows=b.toggle_mute("Chat").unwrap();
        assert_eq!(m.calls()[1],json!({"Command":["FIXTURE",{"SetFaderMuteState":["A","Unmuted"]}]}));
        assert_eq!(m.calls()[2],json!({"Command":["FIXTURE",{"SetVolume":["Chat",target]}]}));
        assert_eq!(find(&rows,"Chat")["muted"],false);
        assert_eq!(m.raw("Chat"),u64::from(target));
        assert!(b.take_feedback().is_none());
    }
    #[test]
    fn volume_zero_mute_memory_is_scoped_and_never_replayed(){
        let m=Mock::start();let mut b=m.backend();
        let rows=b.toggle_mute("Headphones").unwrap();
        assert_eq!(m.raw("Headphones"),0);
        assert_eq!(find(&rows,"Headphones")["muted"],true);
        b.adjust("Headphones",-5.0).unwrap();assert_eq!(m.calls().len(),1);
        m.state.lock().unwrap().status["mixers"]["FIXTURE"]["profile_name"]=json!("different-fixture");
        let rows=b.snapshot().unwrap();
        assert_eq!(find(&rows,"Headphones")["muted"],false);
        assert_eq!(m.calls().len(),1);
        assert!(b.take_feedback().is_none());
        b.toggle_mute("Headphones").unwrap();assert_eq!(m.calls().len(),1);
        m.state.lock().unwrap().status["mixers"]["FIXTURE"]["levels"]["volumes"]["Headphones"]=json!(80);
        b.toggle_mute("Headphones").unwrap();assert_eq!(m.raw("Headphones"),0);
        b.toggle_mute("Headphones").unwrap();assert_eq!(m.raw("Headphones"),80);
    }
    #[test]
    fn failed_or_unconfirmed_command_is_not_retried_or_optimistic(){
        let m=Mock::start();let mut b=m.backend();
        m.state.lock().unwrap().reject=true;
        assert!(b.adjust("Music",20.0).is_err());
        assert!(b.take_feedback().is_none());assert_eq!(m.raw("Music"),100);
        m.state.lock().unwrap().ignore_volume=true;
        assert!(b.adjust("Music",20.0).is_err());
        assert!(b.take_feedback().is_none());assert_eq!(m.calls().len(),2);
        let rows=b.snapshot().unwrap();assert_eq!(find(&rows,"Music")["level"],json!(to_pct(100)));
    }
    #[test]
    fn missing_channel_or_replaced_device_cannot_send(){
        let m=Mock::start();let mut b=m.backend();
        b.snapshot().unwrap();
        m.state.lock().unwrap().status["mixers"]["FIXTURE"]["levels"]["volumes"].as_object_mut().unwrap().remove("Music");
        let rows=b.snapshot().unwrap();
        assert_eq!(find(&rows,"Music")["enabled"],false);
        assert!(find(&rows,"Music")["level"].is_null());
        assert!(b.adjust("Music",10.0).is_err());
        let mut f=m.state.lock().unwrap();
        let orig=f.status["mixers"].as_object_mut().unwrap().remove("FIXTURE").unwrap();
        f.status["mixers"]["OTHER"]=orig;drop(f);
        assert!(b.adjust("Game",10.0).is_err());
        assert!(m.calls().is_empty());
    }
    #[test]
    fn ambiguous_initial_mixer_and_duplicate_pc_alias_disable(){
        let m=Mock::start();let mut b=m.backend();
        let mut f=m.state.lock().unwrap();
        f.status["mixers"]["SECOND"]=f.status["mixers"]["FIXTURE"].clone();drop(f);
        let rows=b.snapshot().unwrap();
        assert_eq!(find(&rows,"Game")["enabled"],false);
        assert!(b.adjust("Game",10.0).is_err());
        m.state.lock().unwrap().status["mixers"].as_object_mut().unwrap().remove("SECOND");
        let mut duplicate=b.test_endpoints.as_ref().unwrap()[0].clone();duplicate.id="duplicate-fixture-game".into();
        b.test_endpoints.as_mut().unwrap().push(duplicate);
        let rows=b.snapshot().unwrap();assert_eq!(find(&rows,"pc:out:game")["enabled"],false);
        assert!(b.adjust("pc:out:game",10.0).is_err());assert!(m.calls().is_empty());
    }
    #[test]
    fn renamed_pinned_alias_with_new_same_name_cannot_route(){
        let m=Mock::start();let mut b=m.backend();
        b.snapshot().unwrap();
        b.test_endpoints.as_mut().unwrap()[0].label="renamed fixture".into();
        b.test_endpoints.as_mut().unwrap().push(Endpoint{id:"new-fixture-game".into(),
            label:"Game (TC-HELICON GoXLR)".into(),flow:Flow::Playback,level:Some(50.0),muted:Some(false)});
        let rows=b.snapshot().unwrap();
        assert_eq!(find(&rows,"pc:out:game")["enabled"],false);
        assert!(b.adjust("pc:out:game",10.0).is_err());
        assert!(m.calls().is_empty());
    }
    #[test]
    fn hardware_confirmation_requires_exact_or_small_quantized_change(){
        assert!(confirmed_raw(100,150,150));
        assert!(confirmed_raw(100,150,149));
        assert!(confirmed_raw(100,150,152));
        assert!(!confirmed_raw(100,150,101));
        assert!(!confirmed_raw(100,150,180));
        assert!(!confirmed_raw(100,101,100));
        assert!(!confirmed_raw(5,0,1));
    }
    #[test]
    fn externally_muted_native_channel_never_implicitly_unmutes(){
        let m=Mock::start();let mut b=m.backend();
        m.state.lock().unwrap().status["mixers"]["FIXTURE"]["fader_status"]["A"]["mute_state"]=json!("MutedToAll");
        assert!(b.adjust("Chat",10.0).is_err());
        assert!(b.take_feedback().is_none());assert!(m.calls().is_empty());
        b.toggle_mute("Chat").unwrap();
        assert_eq!(m.calls(),vec![json!({"Command":["FIXTURE",{"SetFaderMuteState":["A","Unmuted"]}]})]);
    }
    #[test]
    fn exact_windows_binding_does_not_reuse_friendly_name(){
        let m=Mock::start();let mut b=m.backend();
        b.snapshot().unwrap();
        b.test_endpoints.as_mut().unwrap()[1].id="replacement-fixture".into();
        let rows=b.snapshot().unwrap();
        assert_eq!(find(&rows,"pc:in:sample")["enabled"],false);
        assert!(!b.routes.contains_key("pc:in:sample"));
    }

    struct FakeEndpoint {state:Cell<(f64,bool)>,calls:RefCell<Vec<String>>,ignore:Cell<bool>}
    impl FakeEndpoint {
        fn new(level:f64,muted:bool)->Self{Self{state:Cell::new((level,muted)),calls:RefCell::new(vec![]),ignore:Cell::new(false)}}
    }
    impl EndpointVolumeOps for FakeEndpoint{
        fn read_level(&self)->Result<(f64,bool),String>{Ok(self.state.get())}
        fn set_level(&self,level:f64)->Result<(),String>{
            self.calls.borrow_mut().push(format!("volume:{level}"));
            if !self.ignore.get(){self.state.set((level,self.state.get().1));}Ok(())
        }
        fn set_muted(&self,muted:bool)->Result<(),String>{
            self.calls.borrow_mut().push(format!("mute:{muted}"));
            if !self.ignore.get(){self.state.set((self.state.get().0,muted));}Ok(())
        }
    }
    #[test]
    fn windows_endpoint_readback_preserves_mute_and_skips_noops(){
        let f=FakeEndpoint::new(60.0,true);
        assert_eq!(adjust_endpoint(&f,30.0).unwrap(),Some((60.0,90.0)));
        assert_eq!(f.state.get(),(90.0,true));
        assert_eq!(adjust_endpoint(&f,50.0).unwrap(),Some((90.0,100.0)));
        assert_eq!(adjust_endpoint(&f,5.0).unwrap(),None);
        toggle_endpoint(&f).unwrap();
        assert_eq!(f.state.get(),(100.0,false));
        assert_eq!(*f.calls.borrow(),vec!["volume:90","volume:100","mute:false"]);
    }
    #[test]
    #[ignore = "read-only local hardware probe; never runs in automated mock tests"]
    fn live_read_only_snapshot(){
        let mut b=AudioBackend::new();
        let rows=b.snapshot().expect("read-only snapshot");
        let internal=rows.iter().filter(|r|r["group"]=="goxlr" && r["enabled"]==true).count();
        let playback=rows.iter().filter(|r|r["group"]=="playback" && r["enabled"]==true).count();
        let recording=rows.iter().filter(|r|r["group"]=="recording" && r["enabled"]==true).count();
        println!("Read-only live audio snapshot: {internal} internal, {playback} active playback, {recording} active recording controls; no setters called.");
        assert_eq!(internal,11);
        for id in ["pc:out:chat","pc:out:game","pc:out:music","pc:out:sample","pc:out:system","pc:in:broadcast","pc:in:chat-mic","pc:in:sample"]{
            assert_eq!(find(&rows,id)["enabled"],true,"expected exact local source {id}");
        }
        assert!(b.take_feedback().is_none());
    }
    #[test]
    fn windows_endpoint_readback_failure_does_not_retry(){
        let f=FakeEndpoint::new(60.0,false);f.ignore.set(true);
        assert!(adjust_endpoint(&f,10.0).is_err());
        assert!(toggle_endpoint(&f).is_err());
        assert_eq!(f.state.get(),(60.0,false));assert_eq!(f.calls.borrow().len(),2);
    }
}
