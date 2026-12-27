//! Monitor brightness over Windows physical-monitor DDC/CI, with an exact WMI
//! internal-panel fallback. Enumeration is fast and never invokes DDC. Device
//! identity is the active monitor interface path, not a renumberable DISPLAY alias.
//! Only `adjust` can write hardware; discovery and snapshots are read-only.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::HashMap, mem::size_of, sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc::{self, Receiver, TryRecvError}}, thread, time::{Duration, Instant}};
use windows::{core::{w, BOOL, BSTR, PCWSTR}, Win32::{
    Foundation::{LPARAM, RECT},
    Graphics::Gdi::{EnumDisplayDevicesW, EnumDisplayMonitors, GetMonitorInfoW, DISPLAY_DEVICEW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW},
    Devices::Display::{DestroyPhysicalMonitors, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR, GetPhysicalMonitorsFromHMONITOR, GetVCPFeatureAndVCPFeatureReply, SetMonitorBrightness, SetVCPFeature, MC_SET_PARAMETER, MC_VCP_CODE_TYPE, PHYSICAL_MONITOR},
    UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
    System::{Com::{CoCreateInstance, CoInitializeEx, CoSetProxyBlanket, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE},
      Wmi::{IWbemClassObject, IWbemContext, IWbemLocator, IWbemServices, WbemLocator, WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_FLAG_RETURN_WBEM_COMPLETE, WBEM_GENERIC_FLAG_TYPE, WBEM_S_TIMEDOUT},
      Ole::{SafeArrayGetDim, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound},
      Variant::{VariantClear, VariantToBoolean, VariantToStringAlloc, VariantToUInt32, VariantToUInt32Array, VARIANT, VT_ARRAY, VT_UI1, VT_UI4}}
}};

const ACTIVE: u32 = 1;
const EDD_GET_DEVICE_INTERFACE_NAME: u32 = 1;
const BRIGHTNESS_VCP: u8 = 0x10;
const MAX_INFLIGHT: usize = 16;
const IO_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DisplayInfo {
    pub id: String,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub primary: bool,
    pub dpi: u32,
}

#[derive(Clone)]
struct NativeDisplay { info: DisplayInfo, handle: HMONITOR, source: String }

fn from_wide(buffer: &[u16]) -> String {
    String::from_utf16_lossy(&buffer[..buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len())])
}
fn interface_id(value: &str) -> Option<String> {
    // EnumDisplayDevicesW with EDD_GET_DEVICE_INTERFACE_NAME returns this
    // canonical monitor device interface. Reject aliases and malformed paths.
    let id = value.to_ascii_lowercase();
    let path = id.strip_prefix(r"\\?\display#")?;
    let parts: Vec<_> = path.split('#').collect();
    if parts.len() != 3 || parts[0].is_empty() || parts[1].is_empty()
        || parts[2] != "{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}" { return None; }
    Some(id)
}
fn model_code(id: &str) -> &str { id.split('#').nth(1).unwrap_or("monitor") }
fn win_error(operation: &str) -> String { format!("{operation}: {}", windows::core::Error::from_thread()) }

unsafe extern "system" fn collect_monitor(h: HMONITOR, _: HDC, _: *mut RECT, context: LPARAM) -> BOOL {
    let targets = &mut *(context.0 as *mut Vec<NativeDisplay>);
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    if !GetMonitorInfoW(h, &mut info as *mut _ as *mut MONITORINFO).as_bool() { return BOOL(1); }
    let source = from_wide(&info.szDevice);
    let mut physical_ids = Vec::new();
    for index in 0..32 {
        let mut device = DISPLAY_DEVICEW::default();
        device.cb = size_of::<DISPLAY_DEVICEW>() as u32;
        if !EnumDisplayDevicesW(PCWSTR(info.szDevice.as_ptr()), index, &mut device, EDD_GET_DEVICE_INTERFACE_NAME).as_bool() { break; }
        if device.StateFlags.0 & ACTIVE == 0 { continue; }
        let path = from_wide(&device.DeviceID);
        let Some(id) = interface_id(&path) else { return BOOL(1); };
        physical_ids.push((id, from_wide(&device.DeviceString)));
    }
    // Mirror/clone targets or missing device identity cannot be individually
    // addressed safely. Never use the first device or DISPLAY number as fallback.
    if physical_ids.len() != 1 { return BOOL(1); }
    let (id, friendly) = physical_ids.remove(0);
    let rect = info.monitorInfo.rcMonitor;
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if width <= 0 || height <= 0 { return BOOL(1); }
    let mut dx = 96; let mut dy = 96;
    if GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_err() || !(48..=768).contains(&dx) { dx = 96; }
    let label = if friendly.is_empty() || friendly.to_ascii_lowercase().contains("generic") {
        model_code(&id).to_ascii_uppercase()
    } else { format!("{} ({})", friendly, model_code(&id).to_ascii_uppercase()) };
    targets.push(NativeDisplay { handle:h, source, info: DisplayInfo { id, name:label, x:rect.left, y:rect.top, width, height, primary:info.monitorInfo.dwFlags & 1 != 0, dpi:dx } });
    BOOL(1)
}

fn native_displays() -> Result<Vec<NativeDisplay>, String> {
    let mut result = Vec::<NativeDisplay>::new();
    if !unsafe { EnumDisplayMonitors(None, None, Some(collect_monitor), LPARAM((&mut result as *mut Vec<NativeDisplay>) as isize)) }.as_bool() {
        return Err(win_error("Enumerate displays"));
    }
    // Even if an interface unexpectedly appeared under two HMONITORs, neither
    // is a safe target. Exclude duplicates instead of picking one arbitrarily.
    let mut counts = HashMap::new();
    for item in &result { *counts.entry(item.info.id.clone()).or_insert(0usize) += 1; }
    result.retain(|item| counts[&item.info.id] == 1);
    result.sort_by_key(|item| (item.info.x, item.info.y));
    if result.is_empty() { return Err("No uniquely identified active physical displays.".into()); }
    Ok(result)
}

pub fn discover_displays() -> Result<Vec<DisplayInfo>, String> {
    Ok(native_displays()?.into_iter().map(|item| item.info).collect())
}

fn resolve(id: &str) -> Result<NativeDisplay, String> {
    let exact = interface_id(id).ok_or_else(|| "Invalid monitor identity.".to_string())?;
    native_displays()?.into_iter().find(|d| d.info.id == exact).ok_or_else(|| "Monitor disconnected or its identity is ambiguous.".to_string())
}
fn unchanged_target(original: &NativeDisplay) -> Result<(), String> {
    let fresh = resolve(&original.info.id)?;
    if fresh.handle != original.handle || fresh.source != original.source {
        return Err("Monitor topology changed; refresh and retry.".into());
    }
    Ok(())
}

struct Physical(PHYSICAL_MONITOR);
impl Drop for Physical { fn drop(&mut self) { let _ = unsafe { DestroyPhysicalMonitors(&[self.0]) }; } }
impl Physical {
    fn open(monitor: &NativeDisplay) -> Result<Self, String> {
        let mut count = 0;
        unsafe { GetNumberOfPhysicalMonitorsFromHMONITOR(monitor.handle, &mut count) }.map_err(|e| format!("Physical monitor enumeration: {e}"))?;
        if count != 1 { return Err(format!("Expected one physical monitor; found {count}.")); }
        let mut monitors = [PHYSICAL_MONITOR::default()];
        unsafe { GetPhysicalMonitorsFromHMONITOR(monitor.handle, &mut monitors) }.map_err(|e| format!("Open physical monitor: {e}"))?;
        Ok(Self(monitors[0]))
    }
    fn read(&self) -> Result<Reading, String> {
        let (mut min, mut current, mut max) = (0, 0, 0);
        let h = self.0.hPhysicalMonitor;
        if unsafe { GetMonitorBrightness(h, &mut min, &mut current, &mut max) } != 0 {
            if let Ok(reading) = Reading::continuous(min, current, max, Method::Ddc) { return Ok(reading); }
        }
        // Some displays expose luminance as MCCS VCP 0x10 but fail the
        // high-level brightness call. Only use a validated continuous parameter.
        let mut ty = MC_VCP_CODE_TYPE::default();
        let (mut current_vcp, mut max_vcp) = (0, 0);
        if unsafe { GetVCPFeatureAndVCPFeatureReply(h, BRIGHTNESS_VCP, Some(&mut ty), &mut current_vcp, Some(&mut max_vcp)) } != 0 && ty == MC_SET_PARAMETER {
            return Reading::continuous(0, current_vcp, max_vcp, Method::Vcp);
        }
        Err(win_error("DDC brightness read unsupported or failed"))
    }
    fn write(&self, reading: &Reading, target: u32) -> Result<(), String> {
        let h = self.0.hPhysicalMonitor;
        let success = match reading.method {
            Method::Ddc => unsafe { SetMonitorBrightness(h, target) },
            Method::Vcp => unsafe { SetVCPFeature(h, BRIGHTNESS_VCP, target) },
            Method::Wmi => return Err("Invalid DDC operation.".into()),
        };
        if success == 0 { return Err(win_error("Monitor rejected brightness change")); }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Method { Ddc, Vcp, Wmi }
#[derive(Debug, Clone)]
struct Reading { min: u32, current: u32, max: u32, method: Method, levels: Vec<u32> }
impl Reading {
    fn continuous(min: u32, current: u32, max: u32, method: Method) -> Result<Self, String> {
        if min >= max || current < min || current > max { return Err("Monitor returned an invalid brightness range.".into()); }
        Ok(Self { min, current, max, method, levels: Vec::new() })
    }
    fn discrete(current: u32, mut levels: Vec<u32>) -> Result<Self, String> {
        levels.sort_unstable(); levels.dedup();
        if levels.len() < 2 || levels.iter().any(|level| *level > 100) || !levels.contains(&current) {
            return Err("WMI monitor returned invalid discrete brightness levels.".into());
        }
        Ok(Self { min: levels[0], current, max:*levels.last().unwrap(), method:Method::Wmi, levels })
    }
    fn percent(&self) -> f64 {
        if self.method == Method::Wmi { self.current as f64 }
        else { 100.0 * (self.current - self.min) as f64 / (self.max - self.min) as f64 }
    }
    fn relative_target(&self, delta: f64) -> u32 {
        if delta == 0.0 { return self.current; }
        if self.method == Method::Wmi {
            let desired = (self.percent() + delta).clamp(self.min as f64, self.max as f64);
            // Respect actual supported discrete levels; even a tiny positive or
            // negative adjustment chooses the next possible level in that direction.
            if delta > 0.0 { self.levels.iter().copied().find(|v| (*v as f64) >= desired).unwrap_or(self.max) }
            else { self.levels.iter().rev().copied().find(|v| (*v as f64) <= desired).unwrap_or(self.min) }
        } else {
            let desired = (self.percent() + delta).clamp(0.0, 100.0);
            (self.min as f64 + desired / 100.0 * (self.max - self.min) as f64).round().clamp(self.min as f64,self.max as f64) as u32
        }
    }
}

// WMI is used only for an exact active internal-panel instance that exposes
// WmiMonitorBrightness and a matching WmiMonitorBrightnessMethods. An external
// monitor fallback may not exist; no software gamma or overlay is applied.
fn wmi_matches(id: &str, instance: &str) -> bool {
    let Some(normalized) = interface_id(id) else { return false; };
    let fields: Vec<_> = normalized.trim_start_matches(r"\\?\").split('#').collect();
    if fields.len() != 4 { return false; }
    let expected = fields[..3].join("\\");
    let candidate = instance.to_ascii_lowercase();
    if candidate == expected { return true; }
    candidate.strip_prefix(&(expected + "_")).is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
}
struct ComGuard(bool);
impl ComGuard {
    fn open() -> Result<Self, String> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_err() { return Err(format!("WMI COM initialization failed: {hr:?}")); }
        Ok(Self(true))
    }
}
impl Drop for ComGuard { fn drop(&mut self) { if self.0 { unsafe { CoUninitialize() }; } } }
struct OwnedVariant(VARIANT);
impl Drop for OwnedVariant { fn drop(&mut self) { let _ = unsafe { VariantClear(&mut self.0) }; } }
fn prop(obj: &IWbemClassObject, key: PCWSTR) -> Result<OwnedVariant, String> {
    let mut v = OwnedVariant(VARIANT::default());
    unsafe { obj.Get(key, 0, &mut v.0, None, None) }.map_err(|e| format!("WMI property: {e}"))?;
    Ok(v)
}
fn prop_text(obj: &IWbemClassObject, key: PCWSTR) -> Result<String, String> {
    let value = prop(obj, key)?;
    let wide = unsafe { VariantToStringAlloc(&value.0) }.map_err(|e| format!("WMI string: {e}"))?;
    let result = unsafe { wide.to_string() }.map_err(|e| format!("WMI string decoding: {e}"));
    unsafe { CoTaskMemFree(Some(wide.0.cast())) };
    result
}
fn prop_u32(obj: &IWbemClassObject, key: PCWSTR) -> Result<u32,String> {
    let value = prop(obj,key)?;
    unsafe { VariantToUInt32(&value.0) }.map_err(|e| format!("WMI integer: {e}"))
}
fn prop_active(obj: &IWbemClassObject) -> Result<bool,String> {
    let value = prop(obj,w!("Active"))?;
    unsafe { VariantToBoolean(&value.0) }.map(|v| v.as_bool()).map_err(|e| format!("WMI active property: {e}"))
}
fn wmi_level_array(value: &VARIANT) -> Result<Vec<u32>, String> {
    // WmiMonitorBrightness.Level is specifically a uint8 array. Extract its
    // one-dimensional VT_ARRAY|VT_UI1 directly, so a provider's safe array
    // doesn't depend on propsys's u32 conversion rules.
    let inner = unsafe { &*value.Anonymous.Anonymous };
    if inner.vt.0 == (VT_ARRAY.0 | VT_UI1.0) {
        let array = unsafe { inner.Anonymous.parray };
        if array.is_null() || unsafe { SafeArrayGetDim(array) } != 1 {
            return Err("Invalid WMI brightness array.".into());
        }
        let lower = unsafe { SafeArrayGetLBound(array, 1) }.map_err(|e| format!("WMI brightness array: {e}"))?;
        let upper = unsafe { SafeArrayGetUBound(array, 1) }.map_err(|e| format!("WMI brightness array: {e}"))?;
        let count = upper as i64 - lower as i64 + 1;
        if !(2..=101).contains(&count) { return Err("Invalid WMI brightness array length.".into()); }
        let mut levels = Vec::with_capacity(count as usize);
        for index in lower..=upper {
            let mut level = 0u8;
            unsafe { SafeArrayGetElement(array, &index, (&mut level as *mut u8).cast()) }.map_err(|e| format!("WMI brightness array element: {e}"))?;
            levels.push(level as u32);
        }
        return Ok(levels);
    }
    // Some providers return a different integer variant type; only bounded,
    // valid levels survive Reading::discrete's range and current-step validation.
    let mut levels = [0u32; 101]; let mut count = 0;
    unsafe { VariantToUInt32Array(value, &mut levels, &mut count) }.map_err(|e| format!("WMI supported brightness steps: {e}"))?;
    if count as usize > levels.len() { return Err("Invalid WMI brightness steps.".into()); }
    Ok(levels[..count as usize].to_vec())
}
struct WmiSession { service: IWbemServices, _com: ComGuard }
impl WmiSession {
    fn open() -> Result<Self,String> {
        let com = ComGuard::open()?;
        let locator: IWbemLocator = unsafe { CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER) }.map_err(|e| format!("Open WMI: {e}"))?;
        let empty = BSTR::new();
        // WBEM_FLAG_CONNECT_USE_MAX_WAIT is 128, local namespace only.
        let service = unsafe { locator.ConnectServer(&BSTR::from("ROOT\\WMI"), &empty, &empty, &empty, 128, &empty, None::<&IWbemContext>) }.map_err(|e| format!("WMI namespace: {e}"))?;
        // RPC_C_AUTHN_WINNT=10, RPC_C_AUTHZ_NONE=0. Use the local caller's
        // existing token; no credentials, network access or security settings changes.
        unsafe { CoSetProxyBlanket(&service, 10, 0, PCWSTR::null(), RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE, None, EOAC_NONE) }.map_err(|e| format!("WMI proxy: {e}"))?;
        Ok(Self { service, _com:com })
    }
    fn unique_active(&self, query: &str, id: &str) -> Result<IWbemClassObject,String> {
        let enumerator = unsafe { self.service.ExecQuery(&BSTR::from("WQL"), &BSTR::from(query), WBEM_GENERIC_FLAG_TYPE(WBEM_FLAG_FORWARD_ONLY.0 | WBEM_FLAG_RETURN_IMMEDIATELY.0), None::<&IWbemContext>) }.map_err(|e| format!("WMI query: {e}"))?;
        let mut found = None;
        for _ in 0..32 {
            let mut object = [None]; let mut count=0;
            let hr=unsafe { enumerator.Next(750, &mut object, &mut count) };
            if hr.is_err() || hr.0 == WBEM_S_TIMEDOUT.0 { return Err(format!("WMI query did not complete: {hr:?}")); }
            if count == 0 { return found.ok_or_else(|| "No matching active WMI brightness panel.".into()); }
            let Some(obj)=object[0].take() else { return Err("Invalid WMI response.".into()); };
            if wmi_matches(id,&prop_text(&obj,w!("InstanceName"))?) && prop_active(&obj)? {
                if found.is_some() { return Err("Ambiguous WMI brightness panel.".into()); }
                found=Some(obj);
            }
        }
        Err("WMI brightness enumeration exceeded a safe bound.".into())
    }
    fn read(&self,id:&str) -> Result<Reading,String> {
        let obj=self.unique_active("SELECT InstanceName,Active,CurrentBrightness,Level FROM WmiMonitorBrightness",id)?;
        let current=prop_u32(&obj,w!("CurrentBrightness"))?;
        let value=prop(&obj,w!("Level"))?;
        let levels = wmi_level_array(&value.0)?;
        // Ensure the separate write-method object identifies the same one panel.
        self.unique_active("SELECT * FROM WmiMonitorBrightnessMethods",id)?;
        Reading::discrete(current,levels)
    }
    fn write(&self,id:&str,target:u32,cancel:&AtomicBool,native:&NativeDisplay) -> Result<(),String> {
        if target>100 { return Err("Invalid WMI brightness target.".into()); }
        let target_obj=self.unique_active("SELECT * FROM WmiMonitorBrightnessMethods",id)?;
        let path=prop_text(&target_obj,w!("__PATH"))?;
        let mut class=None;
        unsafe { self.service.GetObject(&BSTR::from("WmiMonitorBrightnessMethods"),WBEM_FLAG_RETURN_WBEM_COMPLETE,None::<&IWbemContext>,Some(&mut class),None) }.map_err(|e|format!("WMI brightness method class: {e}"))?;
        let class=class.ok_or_else(||"WMI brightness class unavailable.".to_string())?;
        let mut signature=None; let mut output=None;
        unsafe { class.GetMethod(w!("WmiSetBrightness"),0,&mut signature,&mut output) }.map_err(|e|format!("WMI brightness method: {e}"))?;
        let params=unsafe { signature.ok_or_else(||"WMI brightness parameters unavailable.".to_string())?.SpawnInstance(0) }.map_err(|e|format!("WMI brightness parameters: {e}"))?;
        let mut timeout=OwnedVariant(VARIANT::default()); let mut brightness=OwnedVariant(VARIANT::default());
        unsafe {
            let timeout_value = &mut *timeout.0.Anonymous.Anonymous;
            timeout_value.vt=VT_UI4;
            timeout_value.Anonymous.ulVal=0;
            let brightness_value = &mut *brightness.0.Anonymous.Anonymous;
            brightness_value.vt=VT_UI1;
            brightness_value.Anonymous.bVal=target as u8;
            params.Put(w!("Timeout"),0,&timeout.0,0).map_err(|e|format!("WMI brightness timeout: {e}"))?;
            params.Put(w!("Brightness"),0,&brightness.0,0).map_err(|e|format!("WMI brightness argument: {e}"))?;
        }
        // Native WMI preparation itself can block. Recheck cancellation and
        // topology immediately before submitting the actual requested method.
        cancelled(cancel)?; unchanged_target(native)?; cancelled(cancel)?;
        let mut result=None;
        unsafe { self.service.ExecMethod(&BSTR::from(path),&BSTR::from("WmiSetBrightness"),WBEM_FLAG_RETURN_WBEM_COMPLETE,None::<&IWbemContext>,&params,Some(&mut result),None) }.map_err(|e|format!("WMI rejected brightness change: {e}"))?;
        let result=result.ok_or_else(||"No WMI brightness method result.".to_string())?;
        let status=prop_u32(&result,w!("ReturnValue"))?;
        if status != 0 { return Err(format!("WMI rejected brightness change ({status}).")); }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Operation { Read, Adjust(f64) }
fn status(id:&str, reading:Option<&Reading>, error:Option<String>, changed:bool) -> Value {
    let level=reading.map(Reading::percent);
    json!({"id":id,"level":level,"enabled":reading.is_some()&&error.is_none(),"error":error,"writeVerified":changed})
}
fn cancelled(cancel:&AtomicBool)->Result<(),String>{if cancel.load(Ordering::Acquire){Err("Brightness operation expired before writing.".into())}else{Ok(())}}
fn run_device(id:&str, op:Operation, cancel:&AtomicBool)->Value {
    let native=match resolve(id){Ok(n)=>n,Err(e)=>return status(id,None,Some(e),false)};
    match Physical::open(&native).and_then(|p|p.read().map(|reading|(p,reading))) {
        Ok((physical,reading)) => match op {
            Operation::Read => status(id,Some(&reading),None,false),
            Operation::Adjust(delta) => {
                let target=reading.relative_target(delta);
                if target==reading.current {return status(id,Some(&reading),None,false);}
                if let Err(e)=cancelled(cancel).and_then(|_|unchanged_target(&native)).and_then(|_|cancelled(cancel)) {return status(id,Some(&reading),Some(e),false);}
                let write=physical.write(&reading,target);
                // One actual readback after the requested write, never a second
                // automatic write. A successful API acknowledgement is not a readback.
                let readback=physical.read();
                match (write,readback) {
                    (Ok(()),Ok(actual)) if actual.current == target && actual.method == reading.method=>status(id,Some(&actual),None,true),
                    (Ok(()),Ok(actual))=>status(id,Some(&actual),Some("Monitor reported a different brightness than requested; showing its actual readback.".into()),false),
                    (Err(e),Ok(actual))=>status(id,Some(&actual),Some(e),false),
                    (Err(e),Err(_))=>status(id,None,Some(e),false),
                    (Ok(()),Err(e))=>status(id,None,Some(format!("Brightness write acknowledged, readback failed: {e}")),false),
                }
            }
        },
        Err(ddc_error)=> {
            if cancel.load(Ordering::Acquire){return status(id,None,Some("Brightness read expired.".into()),false);}
            let wmi=match WmiSession::open(){Ok(w)=>w,Err(e)=>return status(id,None,Some(format!("{ddc_error}; WMI: {e}")),false)};
            let reading=match wmi.read(id){Ok(r)=>r,Err(e)=>return status(id,None,Some(format!("{ddc_error}; WMI: {e}")),false)};
            match op {
                Operation::Read=>status(id,Some(&reading),None,false),
                Operation::Adjust(delta)=>{
                    let target=reading.relative_target(delta);
                    if target==reading.current{return status(id,Some(&reading),None,false);}
                    if let Err(e)=cancelled(cancel).and_then(|_|unchanged_target(&native)).and_then(|_|cancelled(cancel)){return status(id,Some(&reading),Some(e),false);}
                    let write=wmi.write(id,target,cancel,&native);let readback=wmi.read(id);
                    match(write,readback){
                        (Ok(()),Ok(actual)) if actual.current == target && actual.method == reading.method=>status(id,Some(&actual),None,true),
                    (Ok(()),Ok(actual))=>status(id,Some(&actual),Some("Monitor reported a different brightness than requested; showing its actual readback.".into()),false),
                        (Err(e),Ok(actual))=>status(id,Some(&actual),Some(e),false),
                        (Err(e),Err(_))=>status(id,None,Some(e),false),
                        (Ok(()),Err(e))=>status(id,None,Some(format!("Brightness write acknowledged, readback failed: {e}")),false),
                    }
                }
            }
        }
    }
}

struct Pending { rx:Receiver<Value>, cancel:Arc<AtomicBool> }
/// Bounded, independent per-monitor native operations. Intended to be called
/// from the host's hardware worker, never the UI thread. Windows DDC can block
/// uninterruptibly; we cap the waiting time and never spawn a second worker for
/// a device whose previous native call is still pending. A timed-out read cannot
/// issue a delayed write (cancel checked before writing). An already submitted
/// native write may complete; report timeout honestly and do not retry it.
pub struct BrightnessBackend { pending:HashMap<String,Pending> }
impl BrightnessBackend {
    pub fn new()->Self { Self { pending:HashMap::new() } }
    fn reap(&mut self) {
        self.pending.retain(|_,p| matches!(p.rx.try_recv(),Err(TryRecvError::Empty)));
    }
    fn start(&mut self,id:&str,op:Operation)->Result<(),String>{
        if self.pending.contains_key(id){return Err("Monitor is still finishing an earlier brightness operation.".into());}
        if self.pending.len()>=MAX_INFLIGHT{return Err("Monitor brightness worker limit reached.".into());}
        let (tx,rx)=mpsc::sync_channel(1);
        let key=id.to_string();let cancel=Arc::new(AtomicBool::new(false));let token=cancel.clone();
        thread::Builder::new().name("monitor-brightness".into()).spawn(move||{let result=run_device(&key,op,&token);let _=tx.send(result);}).map_err(|e|format!("Start monitor reader: {e}"))?;
        self.pending.insert(id.to_owned(),Pending{rx,cancel});Ok(())
    }
    fn finish(&mut self,id:&str,deadline:Instant)->Value {
        let Some(p)=self.pending.get(id) else{return status(id,None,Some("Brightness worker unavailable.".into()),false);};
        let remaining=deadline.saturating_duration_since(Instant::now());
        match p.rx.recv_timeout(remaining){
            Ok(result)=>{self.pending.remove(id);result},
            Err(mpsc::RecvTimeoutError::Disconnected)=>{self.pending.remove(id);status(id,None,Some("Brightness worker stopped.".into()),false)},
            Err(mpsc::RecvTimeoutError::Timeout)=>{p.cancel.store(true,Ordering::Release);status(id,None,Some("Brightness response timed out; the earlier operation must finish before retrying.".into()),false)},
        }
    }
    pub fn snapshot(&mut self)->Result<Vec<Value>,String>{
        self.reap();let displays=discover_displays()?;let deadline=Instant::now()+IO_TIMEOUT;
        let mut jobs=Vec::new();
        for display in displays { let result=self.start(&display.id,Operation::Read);jobs.push((display.id,result)); }
        Ok(jobs.into_iter().map(|(id,result)|match result{Ok(())=>self.finish(&id,deadline),Err(e)=>status(&id,None,Some(e),false)}).collect())
    }
    pub fn adjust(&mut self,id:&str,delta:f64)->Result<Value,String>{
        let exact=interface_id(id).ok_or_else(||"Invalid physical monitor identity.".to_string())?;
        if !delta.is_finite(){return Err("Brightness change must be finite.".into());}
        self.reap();
        self.start(&exact,Operation::Adjust(delta.clamp(-100.0,100.0)))?;
        Ok(self.finish(&exact,Instant::now()+IO_TIMEOUT))
    }
}
impl Default for BrightnessBackend{fn default()->Self{Self::new()}}
impl Drop for BrightnessBackend { fn drop(&mut self){ for p in self.pending.values(){p.cancel.store(true,Ordering::Release);} } }

#[cfg(test)]
mod tests{
    use super::*;
    const ID:&str=r"\\?\DISPLAY#ABC1234#5&abc&0&UID1234#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";
    #[test]fn stable_identity_and_wmi_exact(){assert!(interface_id(ID).is_some());assert_eq!(interface_id(ID),interface_id(&ID.to_lowercase()));assert!(interface_id(r"\\.\DISPLAY1").is_none());assert!(wmi_matches(ID,r"DISPLAY\ABC1234\5&abc&0&UID1234_0"));assert!(!wmi_matches(ID,r"DISPLAY\ABC1234\5&abc&0&UID12345_0"));assert!(!wmi_matches(ID,r"DISPLAY\ABC1234\5&abc&0&UID1234_fake"));}
    #[test]fn arbitrary_range_and_clamp(){let r=Reading::continuous(10,60,110,Method::Ddc).unwrap();assert_eq!(r.percent(),50.0);assert_eq!(r.relative_target(5.0),65);assert_eq!(r.relative_target(-80.0),10);assert_eq!(r.relative_target(80.0),110);assert_eq!(r.relative_target(0.0),60);assert!(Reading::continuous(10,20,10,Method::Ddc).is_err());assert!(Reading::continuous(0,102,100,Method::Vcp).is_err());}
    #[test]fn discrete_steps_and_independent_relative(){let w=Reading::discrete(40,vec![100,40,20,60,80,40]).unwrap();assert_eq!(w.percent(),40.0);assert_eq!(w.relative_target(1.0),60);assert_eq!(w.relative_target(-1.0),20);assert!(Reading::discrete(42,vec![20,40,60]).is_err());let a=Reading::continuous(0,95,100,Method::Ddc).unwrap();let b=Reading::continuous(0,20,100,Method::Ddc).unwrap();assert_eq!(a.relative_target(10.0),100);assert_eq!(b.relative_target(10.0),30);}
    #[test]
    fn wmi_byte_safe_array_supports_exact_discrete_steps() {
        use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
        let mut v = OwnedVariant(VARIANT::default());
        unsafe {
            let array = SafeArrayCreateVector(VT_UI1, -2, 3);
            assert!(!array.is_null());
            let inner = &mut *v.0.Anonymous.Anonymous;
            inner.vt = windows::Win32::System::Variant::VARENUM(VT_UI1.0 | VT_ARRAY.0);
            inner.Anonymous.parray = array;
            for (i, step) in [0u8, 50, 100].iter().enumerate() {
                let index = i as i32 - 2;
                SafeArrayPutElement(array, &index, (step as *const u8).cast()).unwrap();
            }
        }
        let levels = wmi_level_array(&v.0).unwrap();
        assert_eq!(levels, [0, 50, 100]);
        let reading = Reading::discrete(50, levels).unwrap();
        assert_eq!(reading.relative_target(1.0), 100);
    }
    #[test]fn status_has_no_fabricated_value(){let s=status(ID,None,Some("unsupported".into()),false);assert!(s["level"].is_null());assert_eq!(s["enabled"],false);assert_eq!(s["writeVerified"],false);let r=Reading::continuous(0,0,100,Method::Ddc).unwrap();let s=status(ID,Some(&r),None,false);assert_eq!(s["level"],0.0);assert_eq!(s["enabled"],true);assert_eq!(s["writeVerified"],false);}
    #[test]fn invalid_request_and_cancellation_do_not_touch_hardware(){let mut b=BrightnessBackend::new();assert!(b.adjust("display:1",5.0).is_err());assert!(b.adjust(ID,f64::NAN).is_err());let cancel=AtomicBool::new(true);assert!(cancelled(&cancel).is_err());}
    #[test]fn timeout_keeps_one_device_worker_bounded(){let mut b=BrightnessBackend::new();let (tx,rx)=mpsc::sync_channel(1);let cancel=Arc::new(AtomicBool::new(false));b.pending.insert(ID.to_owned(),Pending{rx,cancel:cancel.clone()});let result=b.finish(ID,Instant::now());assert!(result["level"].is_null());assert!(cancel.load(Ordering::Acquire));assert!(b.start(ID,Operation::Read).is_err());tx.send(status(ID,None,Some("done".into()),false)).unwrap();b.reap();assert!(b.pending.is_empty());}
}
