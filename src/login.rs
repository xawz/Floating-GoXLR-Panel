//! App-owned, opt-in Windows login entry. Tests use only a separate mock file;
//! read-only runs never inspect or mutate the user's startup registry.
use serde::{Deserialize,Serialize};
use std::{
    fs::{self,File,OpenOptions},io::{Read,Write},os::windows::{ffi::OsStrExt,fs::MetadataExt},
    path::{Path,PathBuf},sync::atomic::{AtomicU64,Ordering},
};
use windows::{
    core::{w,PCWSTR},
    Win32::{
        Foundation::{WIN32_ERROR,ERROR_SUCCESS,ERROR_FILE_NOT_FOUND,ERROR_MORE_DATA},
        Storage::FileSystem::{MoveFileExW,MOVEFILE_REPLACE_EXISTING,MOVEFILE_WRITE_THROUGH},
        System::Registry::{
            RegOpenKeyExW,RegCreateKeyExW,RegCloseKey,RegQueryValueExW,RegSetValueExW,RegDeleteValueW,
            HKEY,HKEY_CURRENT_USER,REG_VALUE_TYPE,REG_SAM_FLAGS,REG_SZ,REG_BINARY,
            KEY_QUERY_VALUE,KEY_SET_VALUE,REG_OPTION_NON_VOLATILE,
        },
    },
};

const RUN:PCWSTR=w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const APPROVAL:PCWSTR=w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
const NAME:PCWSTR=w!("FloatingGoXLRPanel");
const OWNER:&str="FloatingGoXLRPanel-native-launcher-v1";
const EXE:&str="Floating GOXLR Panel.exe";
const MARKER:&str="launcher-owner.json";
const MAX_EXE:usize=64*1024*1024;
const MAX_VALUE:usize=16*1024;
const MAX_RECORD:usize=4096;
static NEXT_TEMP:AtomicU64=AtomicU64::new(0);

#[derive(Clone,Debug,PartialEq,Eq)]
enum RunState {Absent,Owned,Foreign}

struct Key(HKEY);
impl Drop for Key{fn drop(&mut self){unsafe{let _=RegCloseKey(self.0);}}}
fn reg_error(context:&str,e:WIN32_ERROR)->String{format!("{context}: Windows error {}",e.0)}
fn open_key(path:PCWSTR,access:REG_SAM_FLAGS,create:bool)->Result<Option<Key>,String>{
    let mut h=HKEY::default();
    let status=unsafe{
        if create{
            RegCreateKeyExW(HKEY_CURRENT_USER,path,None,PCWSTR::null(),REG_OPTION_NON_VOLATILE,access,None,&mut h,None)
        }else{RegOpenKeyExW(HKEY_CURRENT_USER,path,None,access,&mut h)}
    };
    if status==ERROR_FILE_NOT_FOUND&&!create{return Ok(None);}
    if status!=ERROR_SUCCESS{return Err(reg_error("Inspect startup settings",status));}
    Ok(Some(Key(h)))
}
fn read_value(k:&Key)->Result<Option<(REG_VALUE_TYPE,Vec<u8>)>,String>{
    // One bounded native read; no untrusted registry-advertised allocation.
    let mut data=vec![0u8;MAX_VALUE];let mut size=data.len()as u32;let mut ty=REG_VALUE_TYPE::default();
    let status=unsafe{RegQueryValueExW(k.0,NAME,None,Some(&mut ty),Some(data.as_mut_ptr()),Some(&mut size))};
    if status==ERROR_FILE_NOT_FOUND{return Ok(None);}
    if status==ERROR_MORE_DATA{return Err("Startup entry is unexpectedly large.".into());}
    if status!=ERROR_SUCCESS{return Err(reg_error("Read startup entry",status));}
    if size as usize>data.len(){return Err("Invalid startup entry length.".into());}
    data.truncate(size as usize);Ok(Some((ty,data)))
}
fn command_bytes(exe:&Path)->Result<Vec<u8>,String>{
    if !exe.is_absolute(){return Err("Startup launcher requires an absolute path.".into());}
    let p:Vec<u16>=exe.as_os_str().encode_wide().collect();
    if p.is_empty()||p.iter().any(|&v|v==0||v==34||v<32){return Err("Invalid startup launcher path.".into());}
    let mut wide=Vec::with_capacity(p.len()+3);
    wide.push(34u16);wide.extend(p);wide.push(34);wide.push(0);
    // Run's documented command line limit is 260 characters.
    if wide.len()>260{return Err("Startup launcher path is too long.".into());}
    Ok(wide.into_iter().flat_map(u16::to_le_bytes).collect())
}
fn classify(raw:Option<(REG_VALUE_TYPE,Vec<u8>)>,expected:&[u8])->RunState{
    match raw{None=>RunState::Absent,Some((ty,data)) if ty==REG_SZ&&data==expected=>RunState::Owned,_=>RunState::Foreign}
}
fn query_run(expected:&[u8])->Result<RunState,String>{
    match open_key(RUN,KEY_QUERY_VALUE,false)?{
        Some(k)=>Ok(classify(read_value(&k)?,expected)),None=>Ok(RunState::Absent)
    }
}
/// Respect an explicit Windows Startup Apps disabled state. Do not tamper
/// with the OS's undocumented approval record or policy. The Run entry
/// itself remains ours, and Windows Settings can re-enable it explicitly.
fn approved()->Result<bool,String>{
    let Some(k)=open_key(APPROVAL,KEY_QUERY_VALUE,false)? else{return Ok(true)};
    match read_value(&k)?{
        None=>Ok(true),
        Some((ty,b)) if ty==REG_BINARY&&b.len()>=4=>{
            match u32::from_le_bytes([b[0],b[1],b[2],b[3]]){2|6=>Ok(true),3|7=>Ok(false),_=>Err("Unknown Windows startup approval state.".into())}
        },
        _=>Err("Unknown Windows startup approval state.".into())
    }
}

fn is_reparse(m:&fs::Metadata)->bool{m.file_attributes()&0x400!=0}
fn ordinary_dir(path:&Path)->Result<(),String>{
    let m=fs::symlink_metadata(path).map_err(|_|"Startup launcher directory is unavailable.")?;
    if !m.is_dir()||is_reparse(&m){return Err("Refusing a redirected startup launcher directory.".into());}
    Ok(())
}
fn regular_exists(path:&Path)->Result<bool,String>{
    match fs::symlink_metadata(path){
        Ok(m) if m.is_file()&&!is_reparse(&m)=>Ok(true),
        Ok(_)=>Err("Refusing a nonregular startup launcher file.".into()),
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>Ok(false),
        Err(_)=>Err("Inspect startup launcher file failed.".into())
    }
}
fn read_bounded(path:&Path,max:usize)->Result<Vec<u8>,String>{
    if !regular_exists(path)?{return Err("Startup launcher file is missing.".into());}
    let f=File::open(path).map_err(|_|"Open startup launcher file failed.")?;
    if f.metadata().map_err(|_|"Inspect startup launcher file failed.")?.len()>max as u64{
        return Err("Startup launcher file exceeds size limit.".into());
    }
    let mut bytes=Vec::new();f.take((max+1)as u64).read_to_end(&mut bytes).map_err(|_|"Read startup launcher file failed.")?;
    if bytes.len()>max{return Err("Startup launcher file exceeds size limit.".into());}
    Ok(bytes)
}
fn wide_path(path:&Path)->Vec<u16>{path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()}
fn write_atomic(dir:&Path,target:&Path,bytes:&[u8],replace:bool)->Result<(),String>{
    ordinary_dir(dir)?;
    if target.parent()!=Some(dir){return Err("Invalid startup launcher destination.".into());}
    let (temp,mut file)=loop{
        let count=NEXT_TEMP.fetch_add(1,Ordering::Relaxed);
        let path=dir.join(format!(".login-{}-{count}.tmp",std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&path){
            Ok(f)=>break(path,f),
            Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>continue,
            Err(_)=>return Err("Create startup launcher temporary file failed.".into())
        }
    };
    let result=(||{
        file.write_all(bytes).and_then(|_|file.sync_all()).map_err(|_|"Write startup launcher failed.")?;
        drop(file);
        if regular_exists(target)?!=replace{return Err("Startup launcher destination changed unexpectedly.".into());}
        let src=wide_path(&temp);let dst=wide_path(target);
        let flags=if replace{MOVEFILE_WRITE_THROUGH|MOVEFILE_REPLACE_EXISTING}else{MOVEFILE_WRITE_THROUGH};
        unsafe{MoveFileExW(PCWSTR(src.as_ptr()),PCWSTR(dst.as_ptr()),flags)}
            .map_err(|_|"Replace startup launcher failed.".to_owned())?;
        Ok(())
    })();
    if result.is_err(){let _=fs::remove_file(&temp);}
    result
}

// These records are accidental-change/ownership checks, not a security
// signature. Only the exact self executable is copied; nothing is fetched
// or executed. Two-phase records survive a crash between file replacements.
#[derive(Clone,Serialize,Deserialize,Debug,PartialEq,Eq)]
#[serde(deny_unknown_fields)]
struct Record{version:[u32;3],len:u64,fingerprint:u64}
impl Record{
    fn from_bytes(bytes:&[u8],version:[u32;3])->Self{
        let fingerprint=bytes.iter().fold(0xcbf29ce484222325u64,|h,b|(h^u64::from(*b)).wrapping_mul(0x100000001b3));
        Self{version,len:bytes.len()as u64,fingerprint}
    }
    fn matches(&self,bytes:&[u8])->bool{Self::from_bytes(bytes,self.version)==*self}
}
#[derive(Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest{owner:String,active:Option<Record>,pending:Option<Record>}
impl Manifest{
    fn initial()->Self{Self{owner:OWNER.into(),active:None,pending:None}}
    fn load(dir:&Path)->Result<Self,String>{
        let path=dir.join(MARKER);
        if !regular_exists(&path)?{
            if regular_exists(&dir.join(EXE))?{return Err("Existing startup launcher is not owned by this app.".into());}
            return Ok(Self::initial());
        }
        let bytes=read_bounded(&path,MAX_RECORD)?;
        let data:Self=serde_json::from_slice(&bytes).map_err(|_|"Startup launcher ownership record is invalid.")?;
        if data.owner!=OWNER||data.active.iter().chain(data.pending.iter()).any(|r|r.len==0||r.len>MAX_EXE as u64){
            return Err("Startup launcher ownership record is invalid.".into());
        }
        Ok(data)
    }
    fn store(&self,dir:&Path)->Result<(),String>{
        let path=dir.join(MARKER);
        let bytes=serde_json::to_vec(self).map_err(|_|"Encode startup launcher ownership record failed.")?;
        write_atomic(dir,&path,&bytes,regular_exists(&path)?)
    }
    fn current(&self,path:&Path)->Result<Option<Record>,String>{
        if !regular_exists(path)?{return Ok(None);}
        let bytes=read_bounded(path,MAX_EXE)?;
        self.pending.iter().chain(self.active.iter()).find(|r|r.matches(&bytes)).cloned()
            .map(Some).ok_or_else(||"Existing startup launcher is not owned or has changed.".into())
    }
}
fn version()->Result<[u32;3],String>{
    let parts=env!("CARGO_PKG_VERSION").split('.').map(str::parse::<u32>).collect::<Result<Vec<_>,_>>()
        .map_err(|_|"Invalid native app version.")?;
    parts.try_into().map_err(|_|"Invalid native app version.".into())
}
fn install_launcher(root:&Path,source:&Path,ver:[u32;3])->Result<(),String>{
    ordinary_dir(root)?;
    let dir=root.join("launcher");
    match fs::create_dir(&dir){
        Ok(())=>{},Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>{},
        Err(_)=>return Err("Create startup launcher directory failed.".into())
    }
    ordinary_dir(&dir)?;
    let target=dir.join(EXE);let mut manifest=Manifest::load(&dir)?;
    let previous=manifest.current(&target)?;
    if previous.as_ref().is_some_and(|r|r.version>ver){return Err("A newer startup launcher is already installed.".into());}
    let source=fs::canonicalize(source).map_err(|_|"Resolve current native executable failed.")?;
    if regular_exists(&target)?&&fs::canonicalize(&target).ok().as_ref()==Some(&source){
        return if previous.is_some(){Ok(())}else{Err("Startup launcher ownership is not verified.".into())};
    }
    let bytes=read_bounded(&source,MAX_EXE)?;
    if bytes.len()<2||&bytes[..2]!=b"MZ"{return Err("Current native application is not a Windows executable.".into());}
    let record=Record::from_bytes(&bytes,ver);
    if previous.as_ref()==Some(&record){return Ok(());}
    // Preserve a valid old record while staging the new copy; use a
    // non-overwrite native rename for first creation. Never remove a launcher
    // on disable (only its opt-in registry value is removed).
    manifest.active=previous.clone();manifest.pending=Some(record.clone());manifest.store(&dir)?;
    write_atomic(&dir,&target,&bytes,previous.is_some())?;
    manifest.active=Some(record);manifest.pending=None;manifest.store(&dir)?;
    Ok(())
}

#[derive(Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
struct MockFile{enabled:bool}
enum Mode{Mock(PathBuf),ReadOnly,Real{root:PathBuf,command:Vec<u8>}}
pub struct Login{mode:Mode,enabled:bool,last_error:Option<String>}
impl Login{
    pub fn new(root:&Path,mock:bool,read_only:bool)->Result<Self,String>{
        if mock&&read_only{return Err("Invalid login test mode.".into());}
        if read_only{return Ok(Self{mode:Mode::ReadOnly,enabled:false,last_error:None});}
        if mock{
            let path=root.join("mock-login.json");
            let enabled=if regular_exists(&path)?{
                serde_json::from_slice::<MockFile>(&read_bounded(&path,MAX_RECORD)?)
                    .map_err(|_|"Invalid mock login preference.")?.enabled
            }else{false};
            return Ok(Self{mode:Mode::Mock(path),enabled,last_error:None});
        }
        let expected=PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("Missing local app data.")?).join("FloatingGoXLRPanel");
        if root!=expected{return Err("Startup is only supported for the default panel profile.".into());}
        let command=command_bytes(&root.join("launcher").join(EXE))?;
        let state=query_run(&command)?;
        if state==RunState::Foreign{return Err("A foreign startup entry has the same name; it was not changed.".into());}
        let mut this=Self{mode:Mode::Real{root:root.into(),command},enabled:false,last_error:None};
        if state==RunState::Owned{
            // An approved normal newer app launch may refresh *only* the
            // already-enabled stable executable. No Run value is changed.
            match approved(){Ok(true)=>{if let Err(e)=this.refresh_launcher(){this.last_error=Some(e);}},Ok(false)=>this.last_error=Some("Windows Startup Apps has disabled the panel.".into()),Err(e)=>this.last_error=Some(e)}
            this.enabled=this.is_enabled();
        }
        Ok(this)
    }
    fn refresh_launcher(&self)->Result<(),String>{
        let Mode::Real{root,..}=&self.mode else{return Ok(())};
        let source=std::env::current_exe().map_err(|_|"Resolve current native application failed.")?;
        install_launcher(root,&source,version()?)
    }
    pub fn is_enabled(&self)->bool{
        match &self.mode{
            Mode::Mock(_)=>self.enabled,Mode::ReadOnly=>false,
            Mode::Real{root,command}=>query_run(command).is_ok_and(|r|r==RunState::Owned)&&approved().unwrap_or(false)
                && ordinary_dir(root).is_ok()&&ordinary_dir(&root.join("launcher")).is_ok()
                && Manifest::load(&root.join("launcher")).and_then(|m|m.current(&root.join("launcher").join(EXE))).is_ok_and(|r|r.is_some()),
        }
    }
    #[allow(dead_code)]
    pub fn last_error(&self)->Option<&str>{self.last_error.as_deref()}
    pub fn set_enabled(&mut self,enabled:bool)->Result<(),String>{
        match &self.mode{
            Mode::ReadOnly=>Err("Startup cannot be changed in read-only mode.".into()),
            Mode::Mock(path)=>{
                ordinary_dir(path.parent().ok_or("Invalid mock login path.")?)?;
                if self.enabled!=enabled{
                    let bytes=serde_json::to_vec(&MockFile{enabled}).map_err(|_|"Encode mock login failed.")?;
                    write_atomic(path.parent().unwrap(),path,&bytes,regular_exists(path)?)?;
                    self.enabled=enabled;
                }
                Ok(())
            },
            Mode::Real{command,..}=>{
                let state=query_run(command)?;
                if state==RunState::Foreign{return Err("A foreign startup entry has the same name; it was not changed.".into());}
                if enabled{
                    if !approved()? && state==RunState::Owned{return Err("Windows Startup Apps has disabled the panel. Re-enable it there.".into());}
                    self.refresh_launcher()?;
                    let k=open_key(RUN,KEY_QUERY_VALUE|KEY_SET_VALUE,true)?.ok_or("Startup key unavailable.")?;
                    match classify(read_value(&k)?,command){
                        RunState::Foreign=>return Err("Startup entry changed; it was not overwritten.".into()),
                        RunState::Owned=>{},
                        RunState::Absent=>{
                            let status=unsafe{RegSetValueExW(k.0,NAME,None,REG_SZ,Some(command))};
                            if status!=ERROR_SUCCESS{return Err(reg_error("Enable startup",status));}
                        }
                    }
                    if classify(read_value(&k)?,command)!=RunState::Owned{return Err("Startup could not be verified.".into());}
                }else if state==RunState::Owned{
                    let k=open_key(RUN,KEY_QUERY_VALUE|KEY_SET_VALUE,false)?.ok_or("Startup key changed.")?;
                    match classify(read_value(&k)?,command){
                        RunState::Foreign=>return Err("Startup entry changed; it was not removed.".into()),
                        RunState::Absent=>{},
                        RunState::Owned=>{
                            let status=unsafe{RegDeleteValueW(k.0,NAME)};
                            if status!=ERROR_SUCCESS&&status!=ERROR_FILE_NOT_FOUND{return Err(reg_error("Disable startup",status));}
                        }
                    }
                    if classify(read_value(&k)?,command)!=RunState::Absent{return Err("Startup removal could not be verified.".into());}
                }
                self.enabled=self.is_enabled();self.last_error=None;
                if self.enabled!=enabled {if enabled && !approved().unwrap_or(false){return Err("Windows Startup Apps has disabled the panel. Re-enable it there.".into());}return Err("Windows startup state could not be verified.".into());}
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    struct Temp(PathBuf);
    impl Temp{
        fn new()->Self{
            let p=std::env::temp_dir().join(format!("floating-goxlr-login-test-{}-{}",std::process::id(),NEXT_TEMP.fetch_add(1,Ordering::Relaxed)));
            fs::create_dir(&p).unwrap();Self(p)
        }
    }
    impl Drop for Temp{fn drop(&mut self){
        // Remove only named fixture files created by these tests, never a
        // recursive path or real profile/registry.
        let launcher=self.0.join("launcher");
        for p in [self.0.join("mock-login.json"),self.0.join("fixture.exe"),launcher.join(EXE),launcher.join(MARKER)]{let _=fs::remove_file(p);}
        let _=fs::remove_dir(launcher);let _=fs::remove_dir(&self.0);
    }}
    #[test]fn mock_only_persists_explicit_toggle_and_readonly_stays_inert(){
        let t=Temp::new();let mut login=Login::new(&t.0,true,false).unwrap();
        assert!(!login.is_enabled());assert!(!t.0.join("mock-login.json").exists());
        login.set_enabled(true).unwrap();assert!(Login::new(&t.0,true,false).unwrap().is_enabled());
        let mut ro=Login::new(&t.0,false,true).unwrap();assert!(!ro.is_enabled());assert!(ro.set_enabled(true).is_err());
        login.set_enabled(false).unwrap();assert!(!Login::new(&t.0,true,false).unwrap().is_enabled());
        assert_eq!(fs::read_to_string(t.0.join("mock-login.json")).unwrap(),"{\"enabled\":false}");
        assert!(!t.0.join("launcher").exists());
    }
    #[test]fn run_only_owns_exact_quoted_utf16_command(){
        let t=Temp::new();let command=command_bytes(&t.0.join(EXE)).unwrap();
        assert_eq!(classify(None,&command),RunState::Absent);
        assert_eq!(classify(Some((REG_SZ,command.clone())),&command),RunState::Owned);
        assert_eq!(classify(Some((REG_BINARY,command.clone())),&command),RunState::Foreign);
        let mut foreign=command.clone();foreign[0]=b'X';
        assert_eq!(classify(Some((REG_SZ,foreign)),&command),RunState::Foreign);
        assert_eq!(command[..2],[34,0]);assert_eq!(command[command.len()-4..],[34,0,0,0]);
    }
    #[test]fn stable_copy_verifies_ownership_and_never_downgrades_or_overwrites_foreign(){
        let t=Temp::new();let source=t.0.join("fixture.exe");
        fs::write(&source,b"MZ fixture v1").unwrap();install_launcher(&t.0,&source,[1,0,0]).unwrap();
        let target=t.0.join("launcher").join(EXE);
        assert_eq!(fs::read(&target).unwrap(),b"MZ fixture v1");
        fs::write(&source,b"MZ fixture v2").unwrap();install_launcher(&t.0,&source,[1,1,0]).unwrap();
        assert_eq!(fs::read(&target).unwrap(),b"MZ fixture v2");
        fs::write(&source,b"MZ fixture old").unwrap();assert!(install_launcher(&t.0,&source,[1,0,0]).is_err());
        assert_eq!(fs::read(&target).unwrap(),b"MZ fixture v2");
        fs::write(&target,b"foreign").unwrap();assert!(install_launcher(&t.0,&source,[2,0,0]).is_err());
        assert_eq!(fs::read(&target).unwrap(),b"foreign");
    }
}

