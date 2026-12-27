use crate::brightness::DisplayInfo;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const VERSION: u32 = 1;
const MAX_SLOTS: u32 = 64;
const MAX_TILES: usize = 128;
const MAX_ROWS: u64 = 4096;
const MAX_PROFILE_BYTES: usize = 1024 * 1024;
const MAX_WIDGET_BYTES: usize = 512 * 1024;
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    pub display_slots: BTreeMap<String, u32>,
    pub widget_state: Value,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DiskProfile {
    version: u32,
    display_slots: BTreeMap<String, u32>,
    widget_state: Value,
}

fn preferences() -> Map<String, Value> {
    Map::from_iter([
        ("monitors".into(), json!({})),
        ("volumeFeedbackEnabled".into(), json!(false)),
        ("audioWheelStep".into(), json!(25)),
        ("brightnessWheelStep".into(), json!(25)),
        ("brightnessLinks".into(), json!([])),
    ])
}

fn wrap_preferences(private: Map<String, Value>) -> Value {
    let mut model = private.clone();
    let mut summaries = Map::new();
    if let Some(monitors) = private.get("monitors").and_then(Value::as_object) {
        for (key, monitor) in monitors {
            let fields = monitor.as_object().expect("validated preferences");
            let summary = ["present","edge","open","opacity","arrowOpacity","autoFold","onTop","brightnessVisible","layoutVersion"]
                .into_iter().filter_map(|k| fields.get(k).map(|v| (k.to_owned(), v.clone())))
                .collect::<Map<_,_>>();
            summaries.insert(key.clone(), Value::Object(summary));
        }
    }
    model.insert("monitors".into(), Value::Object(summaries));
    json!({"modelContent": model, "privateContent": private})
}

impl Default for Profile {
    fn default() -> Self {
        Self { display_slots: BTreeMap::new(), widget_state: wrap_preferences(preferences()) }
    }
}

fn err(message: &str) -> String { format!("Invalid panel preferences: {message}") }
fn bounded_string(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}
fn validate_slots(slots: &BTreeMap<String, u32>) -> Result<BTreeSet<u32>, String> {
    let mut unique = BTreeSet::new();
    if slots.len() > MAX_SLOTS as usize { return Err(err("too many display identities")); }
    for (id, slot) in slots {
        if !bounded_string(id, 4096) || !(1..=MAX_SLOTS).contains(slot) || !unique.insert(*slot) {
            return Err(err("invalid or duplicate stable display slot"));
        }
    }
    Ok(unique)
}
fn slot_key(key: &str, known: &BTreeSet<u32>) -> Result<u32, String> {
    let slot: u32 = key.parse().map_err(|_| err("invalid display slot key"))?;
    if key != slot.to_string() || !known.contains(&slot) {
        return Err(err("unknown display slot"));
    }
    Ok(slot)
}
fn slot_number(value: &Value, known: &BTreeSet<u32>) -> Result<u32, String> {
    let n = value.as_u64().and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| err("display slot must be an integer"))?;
    if !known.contains(&n) { return Err(err("unknown linked display slot")); }
    Ok(n)
}
fn bounded_int(v: &Value, low: u64, high: u64) -> bool {
    v.as_u64().is_some_and(|n| (low..=high).contains(&n))
}
fn bounded_number(v: &Value, low: f64, high: f64) -> bool {
    v.as_f64().is_some_and(|n| n.is_finite() && n >= low && n <= high)
}
fn known_edge(edge: &str) -> bool { matches!(edge, "top" | "right" | "bottom" | "left") }
fn canonical_link_groups(value: &Value, known: &BTreeSet<u32>) -> Result<Value, String> {
    let groups = value.as_array().ok_or_else(|| err("brightness links are not an array"))?;
    if groups.len() > known.len() { return Err(err("too many brightness link groups")); }
    let mut all = BTreeSet::new();
    let mut result = Vec::new();
    for group in groups {
        let list = group.as_array().ok_or_else(|| err("brightness link group is not an array"))?;
        if list.len() < 2 || list.len() > known.len() { return Err(err("invalid link group size")); }
        let mut ids = BTreeSet::new();
        for item in list {
            let id = slot_number(item, known)?;
            if !ids.insert(id) || !all.insert(id) { return Err(err("duplicate or overlapping link group")); }
        }
        result.push(ids.into_iter().collect::<Vec<_>>());
    }
    result.sort();
    Ok(json!(result))
}

fn copy_shared(target: &mut Map<String,Value>, input: &Map<String,Value>, known: &BTreeSet<u32>) -> Result<(),String> {
    if let Some(value) = input.get("volumeFeedbackEnabled") {
        if !value.is_boolean() { return Err(err("invalid sound preference")); }
        target.insert("volumeFeedbackEnabled".into(), value.clone());
    }
    for key in ["audioWheelStep", "brightnessWheelStep"] {
        if let Some(value) = input.get(key) {
            if !bounded_int(value, 1, 100) { return Err(err("invalid scroll step")); }
            target.insert(key.into(), value.clone());
        }
    }
    if let Some(value) = input.get("brightnessLinks") {
        target.insert("brightnessLinks".into(), canonical_link_groups(value, known)?);
    }
    Ok(())
}

fn layout_fields(value: &Value, known: &BTreeSet<u32>) -> Result<Vec<Value>, String> {
    let layout = value.as_array().ok_or_else(|| err("layout is not an array"))?;
    if layout.is_empty() || layout.len() > MAX_TILES { return Err(err("invalid layout tile count")); }
    let mut ids = BTreeSet::new();
    let mut sources = BTreeSet::new();
    let mut result = Vec::new();
    for tile in layout {
        let t = tile.as_object().ok_or_else(|| err("invalid tile"))?;
        let id = t.get("id").and_then(Value::as_str).filter(|s| bounded_string(s,128))
            .ok_or_else(|| err("invalid tile identity"))?;
        let icon = t.get("icon").and_then(Value::as_str)
            .filter(|s| bounded_string(s,64) && s.bytes().all(|c| c.is_ascii_alphanumeric() || c==b'-' || c==b'_'))
            .ok_or_else(|| err("invalid icon identity"))?;
        if !ids.insert(id) { return Err(err("duplicate tile identity")); }
        let source = t.get("source").ok_or_else(|| err("missing tile source"))?;
        if id == "Settings" {
            if !source.is_null() { return Err(err("settings tile has a device source")); }
        } else {
            let name = source.as_str().filter(|s| bounded_string(s,2048)).ok_or_else(|| err("invalid tile source"))?;
            if !sources.insert(name) { return Err(err("duplicate tile source")); }
            if let Some(s) = name.strip_prefix("display:") { slot_key(s, known)?; }
        }
        result.push(json!({"id":id,"source":source,"icon":icon}));
    }
    if !ids.contains("Settings") { return Err(err("settings tile missing")); }
    Ok(result)
}

fn canvas_fields(value: &Value, tile_ids: Option<&BTreeSet<String>>) -> Result<Value, String> {
    let map = value.as_object().ok_or_else(|| err("invalid canvas layout"))?;
    let rows = map.get("rows").filter(|n| bounded_int(n, 1, MAX_ROWS))
        .ok_or_else(|| err("invalid canvas row count"))?.as_u64().unwrap();
    let points = map.get("points").and_then(Value::as_object).ok_or_else(|| err("invalid canvas positions"))?;
    if points.len() > MAX_TILES { return Err(err("too many canvas positions")); }
    let mut clean = Map::new();
    for (tile, raw) in points {
        if !bounded_string(tile,128) || tile_ids.is_some_and(|ids| !ids.contains(tile)) {
            return Err(err("unknown canvas tile identity"));
        }
        let p = raw.as_object().ok_or_else(|| err("invalid canvas position"))?;
        let column = p.get("column").filter(|n| bounded_int(n,0,18)).ok_or_else(|| err("invalid canvas column"))?;
        let row = p.get("row").filter(|n| bounded_int(n,0,rows)).ok_or_else(|| err("invalid canvas row"))?;
        clean.insert(tile.clone(), json!({"column":column,"row":row}));
    }
    Ok(json!({"rows":rows,"points":clean}))
}

fn monitor_fields(old: Option<&Value>, input: &Map<String,Value>, known: &BTreeSet<u32>, allow_present: bool) -> Result<Value,String> {
    let mut out = old.and_then(Value::as_object).cloned().unwrap_or_default();
    if !out.contains_key("present") { out.insert("present".into(),json!(true)); }
    // Older profiles used a fixed 70% idle arrow and manual folding.
    // Materialize those exact defaults while retaining each saved panel's layout.
    if !out.contains_key("arrowOpacity") { out.insert("arrowOpacity".into(),json!(70)); }
    if !out.contains_key("autoFold") { out.insert("autoFold".into(),json!(false)); }
    for key in ["present","open","onTop","autoFold"] {
        if let Some(v) = input.get(key) {
            if !v.is_boolean() { return Err(err("invalid monitor switch")); }
            if key != "present" || allow_present { out.insert(key.into(),v.clone()); }
        }
    }
    if let Some(v) = input.get("edge") {
        if !v.as_str().is_some_and(known_edge) { return Err(err("invalid docking edge")); }
        out.insert("edge".into(), v.clone());
    }
    for (key, low, high, int) in [("offset",0.,1.,false),("opacity",0.,100.,true),("arrowOpacity",0.,100.,true),("width",206.,300.,false),("radius",10.,32.,false)] {
        if let Some(v) = input.get(key) {
            if !(if int { bounded_int(v, low as u64, high as u64) } else { bounded_number(v,low,high) }) {
                return Err(err("monitor setting outside its supported range"));
            }
            out.insert(key.into(),v.clone());
        }
    }
    if let Some(v) = input.get("layoutVersion") {
        if v.as_u64()!=Some(2) { return Err(err("unsupported tile layout version")); }
        out.insert("layoutVersion".into(),v.clone());
    }
    if let Some(v) = input.get("layout") {
        let layout = layout_fields(v,known)?;
        out.insert("layout".into(),Value::Array(layout));
        // A partial layout patch may remove tiles. Retain no stale point identities.
        if !input.contains_key("canvasLayout") {
            let ids: BTreeSet<String> = out["layout"].as_array().unwrap().iter()
                .filter_map(|t| t["id"].as_str().map(str::to_owned)).collect();
            if let Some(points) = out.get_mut("canvasLayout").and_then(|v| v.get_mut("points")).and_then(Value::as_object_mut) {
                points.retain(|id,_| ids.contains(id));
            }
        }
    }
    if let Some(v) = input.get("canvasLayout") {
        let ids = out.get("layout").and_then(Value::as_array).map(|list| list.iter()
            .filter_map(|t| t["id"].as_str().map(str::to_owned)).collect::<BTreeSet<_>>());
        out.insert("canvasLayout".into(),canvas_fields(v,ids.as_ref())?);
    }
    if let Some(v) = input.get("brightnessVisible") {
        let list = v.as_array().ok_or_else(|| err("invalid brightness visibility list"))?;
        if list.len() > known.len() { return Err(err("too many visible brightness slots")); }
        let mut set=BTreeSet::new();
        for item in list { if !set.insert(slot_number(item,known)?) { return Err(err("duplicate visible brightness slot")); } }
        out.insert("brightnessVisible".into(),json!(list));
    }
    if let Some(layout)=out.get("layout").and_then(Value::as_array) {
        let ids=layout.iter().filter_map(|t| t["source"].as_str()?.strip_prefix("display:")?.parse::<u32>().ok()).collect::<Vec<_>>();
        // The old preview kept brightness in a separate visibility list,
        // before layoutVersion 2 unified those circles with audio tiles.
        if out.get("layoutVersion").and_then(Value::as_u64)==Some(2) || !ids.is_empty() || !out.contains_key("brightnessVisible") {
            out.insert("brightnessVisible".into(),json!(ids));
        }
    }
    Ok(Value::Object(out))
}

fn private_input(value: &Value) -> Result<&Map<String,Value>,String> {
    value.get("privateContent").and_then(Value::as_object).or_else(|| value.get("modelContent").and_then(Value::as_object))
        .ok_or_else(|| err("missing widget preferences"))
}
fn normalize_widget(value: &Value, known: &BTreeSet<u32>) -> Result<Value,String> {
    let mut out = preferences();
    if value.is_null() { return Ok(wrap_preferences(out)); }
    let input = private_input(value)?;
    copy_shared(&mut out,input,known)?;
    if let Some(monitors) = input.get("monitors") {
        let list=monitors.as_object().ok_or_else(|| err("invalid monitor settings table"))?;
        if list.len()>known.len() { return Err(err("too many monitor settings")); }
        let mut clean=Map::new();
        for (key, value) in list {
            slot_key(key,known)?;
            let fields=value.as_object().ok_or_else(|| err("invalid monitor settings"))?;
            clean.insert(key.clone(),monitor_fields(None,fields,known,true)?);
        }
        out.insert("monitors".into(),Value::Object(clean));
    }
    Ok(wrap_preferences(out))
}

impl Profile {
    pub fn load(root:&Path)->Result<Self,String> {
        match fs::symlink_metadata(root) {
            Ok(meta) if !meta.is_dir() || is_reparse(&meta) => return Err("Panel settings directory is not an ordinary directory.".into()),
            Ok(_) => {},
            Err(e) if e.kind()==std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(format!("Inspect panel settings directory: {e}")),
        }
        let path=root.join("settings.json");
        match fs::symlink_metadata(&path) {
            Ok(meta) => {
                if !meta.is_file() || is_reparse(&meta) || meta.len()>MAX_PROFILE_BYTES as u64 {
                    return Err("Invalid panel settings file (not a bounded regular file).".into());
                }
                let mut bytes=Vec::new();
                File::open(&path).and_then(|f| f.take((MAX_PROFILE_BYTES+1) as u64).read_to_end(&mut bytes))
                    .map_err(|e| format!("Read panel settings: {e}"))?;
                if bytes.len()>MAX_PROFILE_BYTES {return Err("Panel settings file is too large.".into());}
                let disk:DiskProfile=serde_json::from_slice(&bytes).map_err(|e|format!("Parse panel settings: {e}"))?;
                if disk.version!=VERSION {return Err("Unsupported panel settings version.".into());}
                let known=validate_slots(&disk.display_slots)?;
                let widget_state=normalize_widget(&disk.widget_state,&known)?;
                Ok(Self{display_slots:disk.display_slots,widget_state})
            }
            Err(e) if e.kind()==std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("Open panel settings: {e}")),
        }
    }
    pub fn save(&self, root:&Path)->Result<(),String> {
        let known=validate_slots(&self.display_slots)?;
        let disk=DiskProfile{version:VERSION,display_slots:self.display_slots.clone(),widget_state:normalize_widget(&self.widget_state,&known)?};
        let bytes=serde_json::to_vec_pretty(&disk).map_err(|e|format!("Serialize panel settings: {e}"))?;
        if bytes.len()>MAX_PROFILE_BYTES {return Err("Panel settings exceeds size limit.".into());}
        fs::create_dir_all(root).map_err(|e|format!("Create panel settings directory: {e}"))?;
        let meta=fs::symlink_metadata(root).map_err(|e|format!("Inspect panel settings directory: {e}"))?;
        if !meta.is_dir() || is_reparse(&meta) {return Err("Panel settings directory is not an ordinary directory.".into());}
        let root=fs::canonicalize(root).map_err(|e|format!("Resolve panel settings directory: {e}"))?;
        let target=root.join("settings.json");
        match fs::symlink_metadata(&target) {
            Ok(m) if !m.is_file() || is_reparse(&m) => return Err("Refusing to replace nonregular panel settings.".into()),
            Ok(_) => {},
            Err(e) if e.kind()==std::io::ErrorKind::NotFound => {},
            Err(e) => return Err(format!("Inspect panel settings: {e}")),
        }
        let (temp, mut file)=create_temp(&root)?;
        let result=(|| {
            file.write_all(&bytes).and_then(|_|file.sync_all()).map_err(|e|format!("Write panel settings: {e}"))?;
            drop(file);
            replace_file(&temp,&target)
        })();
        if result.is_err() { let _=fs::remove_file(&temp); }
        result
    }

    pub fn assign_slots(&mut self, displays:&[DisplayInfo])->Result<(),String> {
        let mut next=self.display_slots.clone();
        let mut used=validate_slots(&next)?;
        let mut ids=BTreeSet::new();
        for display in displays {
            if !bounded_string(&display.id,4096) || !ids.insert(display.id.clone()) {
                return Err(err("missing or ambiguous display identity"));
            }
        }
        if displays.iter().filter(|d| d.primary).count()>1 { return Err(err("ambiguous primary display")); }
        let mut new:Vec<&DisplayInfo>=displays.iter().filter(|d| !next.contains_key(&d.id)).collect();
        // A fresh profile gives the primary display slot 1. Subsequent additions
        // never renumber an existing or disconnected exact device identity.
        new.sort_by(|a,b| {
            let prim=if next.is_empty() { b.primary.cmp(&a.primary) } else { std::cmp::Ordering::Equal };
            prim.then_with(|| (a.x,a.y,&a.id).cmp(&(b.x,b.y,&b.id)))
        });
        if next.is_empty() && !new.is_empty() && !new[0].primary {
            return Err(err("primary display was not uniquely identified"));
        }
        for display in new {
            let slot=(1..=MAX_SLOTS).find(|slot| !used.contains(slot)).ok_or_else(||err("no unused stable display slots"))?;
            used.insert(slot);
            next.insert(display.id.clone(),slot);
        }
        self.display_slots=next;
        Ok(())
    }

    pub fn merge_widget_state(&mut self, origin_slot:u32, incoming:&Value, manage_windows:bool)->Result<(),String> {
        let known=validate_slots(&self.display_slots)?;
        if !known.contains(&origin_slot) { return Err(err("unknown originating display")); }
        if serde_json::to_vec(incoming).map_err(|_|err("invalid widget message"))?.len()>MAX_WIDGET_BYTES {
            return Err(err("widget preferences message too large"));
        }
        let normalized=normalize_widget(&self.widget_state,&known)?;
        let mut private=private_input(&normalized)?.clone();
        let input=private_input(incoming)?;
        copy_shared(&mut private,input,&known)?;
        if let Some(value)=input.get("monitors") {
            let list=value.as_object().ok_or_else(||err("invalid monitor settings table"))?;
            if list.len()>known.len(){return Err(err("too many monitor settings"));}
            let monitors=private.get_mut("monitors").and_then(Value::as_object_mut).unwrap();
            for (key, value) in list {
                let slot=slot_key(key,&known)?;
                let fields=value.as_object().ok_or_else(||err("invalid monitor settings"))?;
                if slot==origin_slot {
                    let updated=monitor_fields(monitors.get(key),fields,&known,manage_windows)?;
                    monitors.insert(key.clone(),updated);
                } else if manage_windows {
                    if let Some(present)=fields.get("present") {
                        let present=present.as_bool().ok_or_else(||err("invalid monitor presence"))?;
                        if let Some(old)=monitors.get_mut(key).and_then(Value::as_object_mut) {
                            old.insert("present".into(),json!(present));
                        } else if present {
                            monitors.insert(key.clone(),monitor_fields(None,fields,&known,true)?);
                        }
                    }
                }
            }
        }
        self.widget_state=wrap_preferences(private);
        Ok(())
    }

    pub fn set_docking(&mut self, slot:u32, edge:&str, offset:f64) {
        let Ok(known)=validate_slots(&self.display_slots) else{return};
        if !known.contains(&slot) || !known_edge(edge) || !offset.is_finite() {return;}
        let Ok(normalized)=normalize_widget(&self.widget_state,&known) else{return};
        let mut private=private_input(&normalized).unwrap().clone();
        let monitors=private.get_mut("monitors").and_then(Value::as_object_mut).unwrap();
        let key=slot.to_string();
        let fields=Map::from_iter([("edge".into(),json!(edge)),("offset".into(),json!(offset.clamp(0.,1.)))]);
        if let Ok(updated)=monitor_fields(monitors.get(&key),&fields,&known,false) {
            monitors.insert(key,updated);
            self.widget_state=wrap_preferences(private);
        }
    }
    pub fn monitor_setting(&self, slot:u32)->Option<&Value> {
        self.widget_state.get("privateContent")?.get("monitors")?.get(slot.to_string())
    }
}
pub fn load(root:&Path)->Result<Profile,String>{Profile::load(root)}

#[cfg(windows)]
fn is_reparse(meta:&fs::Metadata)->bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & 0x400 != 0
}
#[cfg(not(windows))]
fn is_reparse(meta:&fs::Metadata)->bool {meta.file_type().is_symlink()}

fn create_temp(root:&Path)->Result<(PathBuf,File),String> {
    for _ in 0..32 {
        let count=NEXT_TEMP.fetch_add(1,Ordering::Relaxed);
        let temp=root.join(format!(".settings-{}-{}.tmp",std::process::id(),count));
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file)=>return Ok((temp,file)),
            Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>continue,
            Err(e)=>return Err(format!("Create temporary panel settings: {e}")),
        }
    }
    Err("Could not create unique temporary panel settings.".into())
}
#[cfg(windows)]
fn replace_file(source:&Path,dest:&Path)->Result<(),String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{core::PCWSTR, Win32::Storage::FileSystem::{MoveFileExW,MOVEFILE_REPLACE_EXISTING,MOVEFILE_WRITE_THROUGH}};
    let s:Vec<u16>=source.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let d:Vec<u16>=dest.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    unsafe{MoveFileExW(PCWSTR(s.as_ptr()),PCWSTR(d.as_ptr()),MOVEFILE_REPLACE_EXISTING|MOVEFILE_WRITE_THROUGH)}
        .map_err(|e|format!("Replace panel settings: {e}"))
}
#[cfg(not(windows))]
fn replace_file(source:&Path,dest:&Path)->Result<(),String>{
    fs::rename(source,dest).map_err(|e|format!("Replace panel settings: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn display(id:&str,x:i32,primary:bool)->DisplayInfo{
        DisplayInfo{id:id.into(),name:id.into(),x,y:0,width:1920,height:1080,primary,dpi:96}
    }
    fn configured()->Profile {
        let mut p=Profile::default();
        p.assign_slots(&[display("right",2560,false),display("left",-1920,false),display("main",0,true)]).unwrap();
        p
    }
    fn layout(name:&str)->Value{
        json!([{"id":"Settings","source":null,"icon":"settings"},{"id":"audio-1","source":name,"icon":"volume-2"}])
    }
    fn message(value:Value)->Value{json!({"privateContent":value})}
    #[test]
    fn names_are_stable_and_disconnected_slots_reserved(){
        let mut p=configured();
        assert_eq!(p.display_slots,BTreeMap::from([("left".into(),2),("main".into(),1),("right".into(),3)]));
        p.assign_slots(&[display("right",-1000,true),display("new",0,false)]).unwrap();
        assert_eq!(p.display_slots["right"],3);assert_eq!(p.display_slots["new"],4);assert_eq!(p.display_slots["left"],2);
        let before=p.clone();
        assert!(p.assign_slots(&[display("new",0,true),display("new",100,false)]).is_err());
        assert_eq!(p,before);
    }
    #[test]
    fn only_origin_layout_merges_and_hardware_values_never_persist(){
        let mut p=configured();
        let original=message(json!({"monitors":{"1":{"present":true,"opacity":56,"layout":layout("Mic")},"2":{"present":true,"opacity":70,"layout":layout("Music")}},"audio":{"Mic":{"level":1}},"brightness":{"1":0},"brightnessLinks":[[2,1]]}));
        p.merge_widget_state(1,&original,true).unwrap();
        let other=p.monitor_setting(2).unwrap().clone();
        p.merge_widget_state(1,&message(json!({"monitors":{"1":{"present":false,"opacity":40},"2":{"present":false,"layout":layout("Chat")}},"audioWheelStep":31,"brightnessWheelStep":15,"volumeFeedbackEnabled":false,"audio":{"Mic":{"level":99}},"brightness":{"1":100}})),false).unwrap();
        assert_eq!(p.monitor_setting(1).unwrap()["opacity"],40);
        assert_eq!(p.monitor_setting(1).unwrap()["present"],true);
        assert_eq!(p.monitor_setting(2).unwrap(),&other);
        let state=&p.widget_state["privateContent"];
        assert!(state.get("audio").is_none() && state.get("brightness").is_none());
        assert_eq!(state["brightnessLinks"],json!([[1,2]]));
        assert_eq!(state["audioWheelStep"],31);assert_eq!(state["brightnessWheelStep"],15);
        assert_eq!(p.widget_state["modelContent"]["monitors"]["1"].get("layout"),None);
    }
    #[test]
    fn manage_window_presence_preserves_independent_layout_and_new_copy(){
        let mut p=configured();
        p.merge_widget_state(1,&message(json!({"monitors":{"1":{"present":true,"layout":layout("Mic")},"2":{"present":true,"layout":layout("Music")}}})),true).unwrap();
        p.merge_widget_state(1,&message(json!({"monitors":{"2":{"present":false,"layout":layout("Chat")},"3":{"present":true,"layout":layout("Game"),"opacity":80}}})),true).unwrap();
        assert_eq!(p.monitor_setting(2).unwrap()["present"],false);
        assert_eq!(p.monitor_setting(2).unwrap()["layout"],layout("Music"));
        assert_eq!(p.monitor_setting(3).unwrap()["layout"],layout("Game"));
        p.set_docking(3,"left",0.25);
        assert_eq!(p.monitor_setting(3).unwrap()["offset"],0.25);
        assert_eq!(p.monitor_setting(3).unwrap()["edge"],"left");
    }
    #[test]
    fn explicit_legacy_brightness_visibility_survives_until_unified(){
        let mut p=configured();
        p.merge_widget_state(1,&message(json!({"monitors":{"1":{"layout":layout("Mic"),"brightnessVisible":[2,3]}}})),false).unwrap();
        assert_eq!(p.monitor_setting(1).unwrap()["brightnessVisible"],json!([2,3]));
        let known=validate_slots(&p.display_slots).unwrap();
        assert_eq!(normalize_widget(&p.widget_state,&known).unwrap(),p.widget_state);
        p.merge_widget_state(1,&message(json!({"monitors":{"1":{"layoutVersion":2,"layout":layout("Mic"),"brightnessVisible":[2,3]}}})),false).unwrap();
        assert_eq!(p.monitor_setting(1).unwrap()["brightnessVisible"],json!([]));
    }
    #[test]
    fn invalid_preferences_are_atomic(){
        let mut p=configured();let before=p.clone();
        for v in [
            json!({"audioWheelStep":0}),json!({"brightnessLinks":[[1,4]]}),json!({"brightnessLinks":[[1,2],[2,3]]}),
            json!({"monitors":{"01":{"opacity":50}}}),json!({"monitors":{"1":{"opacity":-1}}}),json!({"monitors":{"1":{"opacity":101}}}),json!({"monitors":{"1":{"opacity":0.5}}}),
            json!({"monitors":{"1":{"arrowOpacity":-1}}}),json!({"monitors":{"1":{"arrowOpacity":101}}}),
            json!({"monitors":{"1":{"arrowOpacity":0.5}}}),json!({"monitors":{"1":{"autoFold":"true"}}}),
            json!({"monitors":{"1":{"layout":layout("display:4")}}})
        ]{
            assert!(p.merge_widget_state(1,&message(v),false).is_err());assert_eq!(p,before);
        }
    }
    #[test]
    fn native_atomic_save_load_replacement(){
        let root=std::env::temp_dir().join(format!("floating-panel-profile-test-{}-{}",std::process::id(),NEXT_TEMP.fetch_add(1,Ordering::Relaxed)));
        fs::create_dir(&root).unwrap();
        let mut p=configured();assert_eq!(Profile::load(&root).unwrap(),Profile::default());
        p.merge_widget_state(1,&message(json!({"monitors":{"1":{"present":true,"opacity":55,"layout":layout("display:2")}},"audio":{"Mic":1}})),false).unwrap();
        p.save(&root).unwrap();assert_eq!(Profile::load(&root).unwrap(),p);
        p.merge_widget_state(1,&message(json!({"monitors":{"1":{"opacity":0,"arrowOpacity":0,"autoFold":true}}})),false).unwrap();
        p.set_docking(1,"top",0.7);p.save(&root).unwrap();assert_eq!(Profile::load(&root).unwrap(),p);
        let reloaded=Profile::load(&root).unwrap();
        assert_eq!(reloaded.monitor_setting(1).unwrap()["opacity"],json!(0));
        assert_eq!(reloaded.monitor_setting(1).unwrap()["arrowOpacity"],json!(0));
        assert_eq!(reloaded.monitor_setting(1).unwrap()["autoFold"],json!(true));
        let text=fs::read_to_string(root.join("settings.json")).unwrap();
        assert!(!text.contains("\"audio\":")&&!text.contains("\"brightness\":"));
        assert_eq!(fs::read_dir(&root).unwrap().count(),1);
        fs::remove_file(root.join("settings.json")).unwrap();fs::remove_dir(root).unwrap();
    }
}