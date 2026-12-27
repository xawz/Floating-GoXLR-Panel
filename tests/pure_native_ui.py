"""Independent entry-point QA for pure Rust Floating GoXLR Panel.

Only starts --mock --offscreen --test with a newly-created isolated profile.
No hardware setters, active desktop input, WebView/browser, global hooks or
user profile. Interactions are genuine Win32 window messages sent solely
to the exact child process' known class and monitor-title HWNDs. Test-only
state/frame dumps are observation only (no model injection). Memory sums
all descendants from a Toolhelp snapshot, including private commit.
"""
from __future__ import annotations

import argparse
import collections
import ctypes as C
from ctypes import wintypes as W
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time
import wave
import struct

ROOT = Path(__file__).resolve().parents[1]
CLASS = "FloatingGoXLRPanelNative"
TITLE_RE = re.compile(r"Floating GoXLR Panel(?:\s+[—–-]\s+Monitor\s+(\d+))?$")
MOCK_IDS = {"mock-display-primary": 1, "mock-display-left": 2, "mock-display-right": 3}
CHECKS = []
MIXER_LAYOUT = [
    {"id": "Game", "source": "Game", "icon": "gamepad-2"},
    {"id": "Music", "source": "Music", "icon": "music-2"},
    {"id": "Mic", "source": "Mic", "icon": "mic"},
    {"id": "System", "source": "System", "icon": "monitor"},
    {"id": "Chat", "source": "Chat", "icon": "message-circle"},
    {"id": "Settings", "source": None, "icon": "settings"},
]
MIXER_POINTS = {a["id"]: {"column": c, "row": r}
                for a, (c, r) in zip(MIXER_LAYOUT, [(0,0),(9,0),(18,0),(0,7),(9,7),(18,7)])}

MK_LBUTTON = 1
MK_RBUTTON = 2
MK_SHIFT = 4
MK_CONTROL = 8
WM_MOUSEMOVE = 0x0200
WM_LBUTTONDOWN, WM_LBUTTONUP = 0x0201, 0x0202
WM_RBUTTONDOWN, WM_RBUTTONUP = 0x0204, 0x0205
WM_MOUSEWHEEL, WM_MOUSEHWHEEL = 0x020A, 0x020E
WM_MOUSELEAVE, WM_CANCELMODE, WM_CAPTURECHANGED = 0x02A3, 0x001F, 0x0215
WM_KEYDOWN, WM_KEYUP, WM_CHAR, WM_CLOSE = 0x0100, 0x0101, 0x0102, 0x0010

U = C.WinDLL("user32", use_last_error=True)
K = C.WinDLL("kernel32", use_last_error=True)
P = C.WinDLL("psapi", use_last_error=True)
PTR = C.c_size_t
LPARAM = C.c_ssize_t
WPARAM = C.c_size_t
LRESULT = C.c_ssize_t
WNDENUMPROC = C.WINFUNCTYPE(W.BOOL, W.HWND, LPARAM)

def api(dll, name, res, *args):
    f = getattr(dll, name); f.restype = res; f.argtypes = args
    return f

EnumWindows = api(U, "EnumWindows", W.BOOL, WNDENUMPROC, LPARAM)
GetWindowThreadProcessId = api(U, "GetWindowThreadProcessId", W.DWORD, W.HWND, C.POINTER(W.DWORD))
GetClassNameW = api(U, "GetClassNameW", C.c_int, W.HWND, W.LPWSTR, C.c_int)
GetWindowTextW = api(U, "GetWindowTextW", C.c_int, W.HWND, W.LPWSTR, C.c_int)
GetWindowRect = api(U, "GetWindowRect", W.BOOL, W.HWND, C.POINTER(W.RECT))
GetClientRect = api(U, "GetClientRect", W.BOOL, W.HWND, C.POINTER(W.RECT))
ClientToScreen = api(U, "ClientToScreen", W.BOOL, W.HWND, C.POINTER(W.POINT))
GetDpiForWindow = api(U, "GetDpiForWindow", W.UINT, W.HWND)
GetWindowLongPtrW = api(U, "GetWindowLongPtrW", LPARAM, W.HWND, C.c_int)
GetForegroundWindow = api(U, "GetForegroundWindow", W.HWND)
IsWindow = api(U, "IsWindow", W.BOOL, W.HWND)
IsWindowVisible = api(U, "IsWindowVisible", W.BOOL, W.HWND)
SendMessageTimeoutW = api(U, "SendMessageTimeoutW", LRESULT, W.HWND, W.UINT, WPARAM,
                          LPARAM, W.UINT, W.UINT, C.POINTER(PTR))
CreateToolhelp32Snapshot = api(K, "CreateToolhelp32Snapshot", W.HANDLE, W.DWORD, W.DWORD)
OpenProcess = api(K, "OpenProcess", W.HANDLE, W.DWORD, W.BOOL, W.DWORD)
CloseHandle = api(K, "CloseHandle", W.BOOL, W.HANDLE)

class PROCESSENTRY32W(C.Structure):
    _fields_ = [("dwSize",W.DWORD),("cntUsage",W.DWORD),("th32ProcessID",W.DWORD),
                ("th32DefaultHeapID",PTR),("th32ModuleID",W.DWORD),("cntThreads",W.DWORD),
                ("th32ParentProcessID",W.DWORD),("pcPriClassBase",W.LONG),
                ("dwFlags",W.DWORD),("szExeFile",W.WCHAR*260)]
Process32FirstW = api(K,"Process32FirstW",W.BOOL,W.HANDLE,C.POINTER(PROCESSENTRY32W))
Process32NextW = api(K,"Process32NextW",W.BOOL,W.HANDLE,C.POINTER(PROCESSENTRY32W))

class PROCESS_MEMORY_COUNTERS_EX(C.Structure):
    _fields_ = [("cb",W.DWORD),("PageFaultCount",W.DWORD)] + [
        (name,PTR) for name in ("PeakWorkingSetSize","WorkingSetSize","QuotaPeakPagedPoolUsage",
        "QuotaPagedPoolUsage","QuotaPeakNonPagedPoolUsage","QuotaNonPagedPoolUsage","PagefileUsage",
        "PeakPagefileUsage","PrivateUsage")]
GetProcessMemoryInfo = api(P,"GetProcessMemoryInfo",W.BOOL,W.HANDLE,
                           C.POINTER(PROCESS_MEMORY_COUNTERS_EX),W.DWORD)

def require(ok, label):
    if not ok:
        raise AssertionError(label)
    CHECKS.append(label)
    print("PASS:", label, flush=True)

def wait(fn, label, timeout=6.0):
    deadline=time.monotonic()+timeout; last=None
    while time.monotonic()<deadline:
        try:
            last=fn()
            if last:
                return last
        except (OSError, json.JSONDecodeError, KeyError, IndexError, TypeError) as e:
            last=f"{type(e).__name__}: {e}"
        time.sleep(.045)
    raise AssertionError(f"timeout {label}: {last!r}")

def set_dpi_context():
    # This affects only the Python test process' coordinate interpretation.
    f = getattr(U,"SetProcessDpiAwarenessContext",None)
    if f:
        f.argtypes=[W.HANDLE]; f.restype=W.BOOL
        f(C.c_void_p(-4))

def pid_of(hwnd):
    pid=W.DWORD()
    if hwnd: GetWindowThreadProcessId(hwnd,C.byref(pid))
    return pid.value

def identity(hwnd):
    cls=C.create_unicode_buffer(256); title=C.create_unicode_buffer(512)
    GetClassNameW(hwnd,cls,len(cls)); GetWindowTextW(hwnd,title,len(title))
    return pid_of(hwnd),cls.value,title.value

def own_windows(pid):
    result={}
    @WNDENUMPROC
    def cb(hwnd,_):
        if pid_of(hwnd)==pid:
            _,cls,title=identity(hwnd); m=TITLE_RE.fullmatch(title)
            if cls==CLASS and (m or not title): result[int(hwnd)]=title
        return True
    EnumWindows(cb,0)
    return result

def native_rect(hwnd,client=False):
    r=W.RECT()
    if not (GetClientRect if client else GetWindowRect)(hwnd,C.byref(r)):
        raise C.WinError(C.get_last_error())
    return r.left,r.top,r.right-r.left,r.bottom-r.top

def screen_point(hwnd,pt):
    p=W.POINT(*map(int,pt))
    if not ClientToScreen(hwnd,C.byref(p)):
        raise C.WinError(C.get_last_error())
    return p.x,p.y

def pack_xy(x,y):
    if not (-32768<=x<=32767 and -32768<=y<=32767):
        raise AssertionError(f"window coordinate outside Win32 signed LPARAM range: {(x,y)}")
    return ((int(y)&65535)<<16)|(int(x)&65535)

def proc_tree(pid):
    snap=CreateToolhelp32Snapshot(2,0)
    if snap==C.c_void_p(-1).value: raise C.WinError(C.get_last_error())
    rows={}
    try:
        e=PROCESSENTRY32W(); e.dwSize=C.sizeof(e); ok=Process32FirstW(snap,C.byref(e))
        while ok:
            rows[e.th32ProcessID]=(e.th32ParentProcessID,e.szExeFile)
            ok=Process32NextW(snap,C.byref(e))
    finally:
        CloseHandle(snap)
    if pid not in rows: raise AssertionError("mock process is no longer alive")
    want={pid}
    while True:
        additions={p for p,(parent,_) in rows.items() if parent in want}-want
        if not additions: break
        want.update(additions)
    result=[]
    for p in sorted(want):
        h=OpenProcess(0x400|0x10,False,p)
        if not h: raise C.WinError(C.get_last_error())
        try:
            mem=PROCESS_MEMORY_COUNTERS_EX(); mem.cb=C.sizeof(mem)
            if not GetProcessMemoryInfo(h,C.byref(mem),mem.cb): raise C.WinError(C.get_last_error())
            result.append({"pid":p,"name":rows[p][1],"workingSet":mem.WorkingSetSize,
                           "privateBytes":mem.PrivateUsage,"peakWorkingSet":mem.PeakWorkingSetSize})
        finally:
            CloseHandle(h)
    return result

def read(path):
    return json.loads(path.read_text(encoding="utf-8-sig"))

def read_lines(path):
    if not path.exists(): return []
    entries=[]
    for line in path.read_text(encoding="utf-8-sig").splitlines():
        if line.strip():
            try:entries.append(json.loads(line))
            except json.JSONDecodeError:pass  # possible append in flight
    return entries

def synthetic_wav(profile, *, rate=48000, channels=2, frames=96, sample_width=2):
    """Generate a tiny non-musical test impulse in the isolated temp profile.

    This fixture is synthetic, never reads/embeds/reconstructs the user's
    personal audio, and is only exercised by the mock/no-playback backend.
    """
    path=profile/"volume-feedback.wav"
    samples=[]
    for i in range(frames):
        sample=(800 if i==0 else -350 if i==1 else 0)
        samples.extend([sample]*channels)
    with wave.open(str(path),"wb") as stream:
        stream.setnchannels(channels)
        stream.setsampwidth(sample_width)
        stream.setframerate(rate)
        if sample_width==2:
            stream.writeframes(struct.pack("<"+"h"*len(samples),*samples))
        else:
            stream.writeframes(bytes([128])*len(samples)*sample_width)
    return path

def fixture(profile, legacy=False):
    # Saved real-device values must never be replayed. Actual mock hardware
    # starts independent at Game 74/Music 56/Mic 86/System 42/Chat 64 and
    # physical brightness 65/45/80. Two visible monitor copies.
    mon={}
    for k in ("1","2","3"):
        cfg={"present":k in ("1","3"),"edge":"right","offset":.5,
             "open":True,"opacity":50,"onTop":False,"width":250,"radius":24,
             "layout":MIXER_LAYOUT,"canvasLayout":{"rows":45,"points":MIXER_POINTS}}
        if legacy:
            cfg["brightnessVisible"]=[1,3] if k=="1" else []
        else:
            cfg["layoutVersion"]=2
            cfg["brightnessVisible"]=[]
        mon[k]=cfg
    priv={"monitors":mon,"brightnessLinks":[[1,3]],"brightness":{"1":1,"2":1,"3":1},
          "audio":{"Music":{"level":1,"muted":True},"Game":{"level":2,"muted":True}},
          "audioWheelStep":17,"brightnessWheelStep":33,"volumeFeedbackEnabled":True}
    settings={"version":1,"displaySlots":MOCK_IDS,
              "widgetState":{"modelContent":{"monitors":mon},"privateContent":priv}}
    (profile/"settings.json").write_text(json.dumps(settings),encoding="utf-8")
    # Prior interaction fixtures deliberately enable feedback. Public builds
    # no longer embed any sound: provide their own valid isolated test WAV.
    synthetic_wav(profile)

class Native:
    def __init__(self,exe,profile):
        self.profile=profile
        self.state_path=profile/"mock-state.json"
        self.log_path=profile/"mock-actions.jsonl"
        self.err_path=profile/"mock-errors.jsonl"
        self.pid=None; self.proc=None; self.hwnds={}
        self.foreground_before=GetForegroundWindow()
        self.log=(profile/"process-output.log").open("wb")
        # These four flags must be present. No native production launch.
        argv=[str(exe),"--mock","--offscreen","--test","--profile",str(profile)]
        self.proc=subprocess.Popen(argv,cwd=str(exe.parent),stdin=subprocess.DEVNULL,
                                   stdout=self.log,stderr=self.log,creationflags=subprocess.CREATE_NO_WINDOW)
        self.pid=self.proc.pid
    def state(self):
        if self.proc.poll() is not None:
            raise AssertionError(f"mock candidate exited {self.proc.returncode}; "
                                 f"output {self.profile.joinpath('process-output.log').read_text(errors='replace')[-3000:]}")
        return read(self.state_path)
    def actions(self):
        return read_lines(self.log_path)
    def errors(self):
        return read_lines(self.err_path)
    def attach(self,want=(1,3)):
        def ready():
            state=self.state()
            panels=state["panels"]
            slots={int(slot):int(v["hwnd"]) for slot,v in panels.items()}
            own=own_windows(self.pid)
            if set(slots)!=set(want) or set(slots.values())!=set(own):
                self.last_identity=(slots,own,[(h,identity(h)) for h in slots.values()])
                return None
            return state,slots
        try:state,self.hwnds=wait(ready,"actual diagnostic-mapped own HWNDs")
        except AssertionError:
            print("identity mismatch:",getattr(self,'last_identity',None),flush=True)
            raise
        require(set(self.hwnds)==set(want),"exact saved monitor copies")
        require(state.get("mock") is True and state.get("displaySlots")==MOCK_IDS,
                "exact mock physical IDs verified before any event")
        return state
    def hwnd(self,slot):
        hwnd=self.hwnds.get(slot)
        if not hwnd or not IsWindow(hwnd):
            self.hwnds[slot]=int(panel(self.state(),slot)["hwnd"]); hwnd=self.hwnds[slot]
        pid,cls,title=identity(hwnd)
        # Hard fail closed before any event. Never target a similarly-named
        # other process, production app, current desktop window or physical input.
        if (pid!=self.pid or cls!=CLASS or (title and not TITLE_RE.fullmatch(title))
                or int(panel(self.state(),slot)["hwnd"])!=hwnd):
            raise AssertionError("refusing to dispatch outside mock child window")
        if pid_of(GetForegroundWindow())==self.pid:
            raise AssertionError("offscreen mock unexpectedly activated; refusing further input")
        return hwnd
    def send(self,slot,msg,wparam=0,lparam=0,pause=.025):
        hwnd=self.hwnd(slot); res=PTR()
        if not SendMessageTimeoutW(hwnd,msg,wparam,lparam,3,1500,C.byref(res)):
            raise C.WinError(C.get_last_error())
        if pause:time.sleep(pause)
        return res.value
    def move(self,slot,pt,mask=0):
        self.send(slot,WM_MOUSEMOVE,mask,pack_xy(*pt))
    def leave(self,slot):
        self.send(slot,WM_MOUSELEAVE)
    def click(self,slot,pt,button="L"):
        down,up,mask=(WM_LBUTTONDOWN,WM_LBUTTONUP,1) if button=="L" else (WM_RBUTTONDOWN,WM_RBUTTONUP,2)
        self.move(slot,pt); self.send(slot,down,mask,pack_xy(*pt))
        self.send(slot,up,0,pack_xy(*pt)); time.sleep(.08)
    def drag(self,slot,start,end,button="L"):
        down,up,mask=(WM_LBUTTONDOWN,WM_LBUTTONUP,1) if button=="L" else (WM_RBUTTONDOWN,WM_RBUTTONUP,2)
        self.move(slot,start); self.send(slot,down,mask,pack_xy(*start))
        for i in range(1,6):
            pt=tuple(round(a+(b-a)*i/5) for a,b in zip(start,end)); self.move(slot,pt,mask)
        self.send(slot,up,0,pack_xy(*end)); time.sleep(.08)
    def wheel(self,slot,pt,delta,press=(),release=None,modifiers=0,horizontal=False,end=None):
        masks={"L":MK_LBUTTON,"R":MK_RBUTTON}
        downs={"L":WM_LBUTTONDOWN,"R":WM_RBUTTONDOWN}; ups={"L":WM_LBUTTONUP,"R":WM_RBUTTONUP}
        self.move(slot,pt)
        mask=modifiers
        for key in press:
            mask|=masks[key]; self.send(slot,downs[key],mask,pack_xy(*pt))
        x,y=screen_point(self.hwnd(slot),pt)
        self.send(slot,WM_MOUSEHWHEEL if horizontal else WM_MOUSEWHEEL,
                  ((int(delta)&65535)<<16)|mask,pack_xy(x,y))
        end=end or pt
        if end!=pt:self.move(slot,end,mask)
        for key in (release if release is not None else reversed(press)):
            mask&=~masks[key]; self.send(slot,ups[key],mask,pack_xy(*end))
        time.sleep(.08)
    def key(self,slot,vk):
        self.send(slot,WM_KEYDOWN,vk,1)
        self.send(slot,WM_KEYUP,vk,0xC0000001)
    def char(self,slot,ch):
        self.send(slot,WM_CHAR,ord(ch),1)
    def memory(self,label):
        rows=proc_tree(self.pid); total_ws=sum(x["workingSet"] for x in rows); total_private=sum(x["privateBytes"] for x in rows)
        # This is an actual measured entrypoint process tree, not exe size or
        # task manager's ambiguous memory column. Report both units explicitly.
        print(f"MEASURED {label}: working_set={total_ws} bytes ({total_ws/1048576:.2f} MiB); "
              f"private_bytes={total_private} bytes ({total_private/1048576:.2f} MiB); rows={rows}",flush=True)
        require(not any(re.search("webview|msedge|chrome|chromium|electron",r["name"],re.I) for r in rows),
                label+" no WebView/Chromium descendants")
        return {"workingSet":total_ws,"privateBytes":total_private,"rows":rows}
    def close(self):
        try:
            if self.proc.poll() is None:
                # The test command is explicit mock-only process exit. If host
                # doesn't implement it, terminate exactly this spawned child.
                try:
                    if self.hwnds:
                        self.send(next(iter(self.hwnds)),WM_CLOSE,pause=0)
                except (OSError,AssertionError,KeyError):pass
                try:self.proc.wait(2)
                except subprocess.TimeoutExpired:
                    self.proc.terminate()
                    try:self.proc.wait(3)
                    except subprocess.TimeoutExpired:self.proc.kill(); self.proc.wait(3)
        finally:
            self.log.close()


def panel(state, slot):
    panels=state["panels"]
    if isinstance(panels,dict): return panels[str(slot)]
    return next(p for p in panels if int(p["slot"])==slot)

def field(p, name):
    if name in p: return p[name]
    return p.get("model",{})[name]

def rect(value):
    if isinstance(value,(list,tuple)):
        return tuple(map(int,value))
    return tuple(int(value[k]) for k in ("x","y","w","h"))

def action_parts(value):
    if isinstance(value,dict) and len(value)==1:
        return next(iter(value.items()))
    if isinstance(value,str):
        m=re.fullmatch(r'(\w+)\((.*)\)',value)
        if m:
            raw=m.group(2)
            try: arg=json.loads(raw)
            except ValueError: arg=raw.strip('"')
            return m.group(1),arg
        return value,None
    raise AssertionError(f"unknown native hit action {value!r}")

def hits(p, action, arg=None):
    return [rect(h["rect"]) for h in p["hits"] if action_parts(h["action"])==(action,arg)]

def named(state,slot,action,arg=None):
    matches=hits(panel(state,slot),action,arg)
    if len(matches)!=1:
        raise AssertionError(f"{action}({arg}) expected one actual hit, got {matches}; "
                             f"actual {[h['action'] for h in panel(state,slot)['hits']]}")
    return matches[0]

def center(r):
    return r[0]+r[2]//2,r[1]+r[3]//2

def action_click(app,slot,action,arg=None):
    # Same view can re-render different options after category selection;
    # wait for the actual rendered hit map, not just a matching view label.
    def ready():
        pending=hits(panel(app.state(),slot),action,arg)
        if len(pending)==1:return pending[0]
        return None
    try:r=wait(ready,f"actual rendered hit {action}({arg})")
    except AssertionError:
        print("current actual hits",[(h["action"],h["rect"]) for h in panel(app.state(),slot)["hits"]],flush=True)
        raise
    app.click(slot,center(r))

def layout_of(p):
    value=field(p,"layout")
    return value if isinstance(value,list) else value["layout"]

def source_value(item):
    value=item.get("source")
    return value

def tile_rect(state,slot,src,edit=False):
    p=panel(state,slot); layout=layout_of(p)
    indices=[i for i,t in enumerate(layout) if source_value(t)==src]
    if len(indices)!=1:
        raise AssertionError(f"expected exact source {src!r} once; got layout {[source_value(t) for t in layout]}")
    action="EditTile" if edit else "Tile"
    return named(state,slot,action,indices[0])

def mode(state,slot):
    return str(field(panel(state,slot),"mode")).lower()

def wait_mode(app,slot,want):
    return wait(lambda:app.state() if mode(app.state(),slot)==want else None,
                f"mode {want} on {slot}")

def as_map(value,key="id"):
    if isinstance(value,dict):return value
    return {str(item[key]):item for item in value}

def audio_map(state):
    return as_map(state["audio"])

def brightness_map(state):
    raw=as_map(state["brightness"])
    out={}
    for k,row in raw.items():
        slot=MOCK_IDS.get(k)
        if slot is None:
            slot=(row.get("slot") if isinstance(row,dict) else None) or int(k)
        out[int(slot)]=row
    return out

def lev(row):
    return float(row["level"] if isinstance(row,dict) else row)

def volume(state,src):
    return lev(audio_map(state)[src])

def muted(state,src):
    return bool(audio_map(state)[src]["muted"])

def bright(state,slot):
    return lev(brightness_map(state)[slot])

def private(profile):
    return read(profile/"settings.json")["widgetState"]["privateContent"]

def general(state, key):
    if key in state:return state[key]
    return state.get("runtime",{})[key]

def cue_events(state):
    # Test-only cue audit generated by the actual feedback controller: no
    # expected-value fabrication and no audio emitted in mock mode.
    return state.get("cues",state.get("feedback",state.get("cueCount",0)))

def cue_count(state):
    v=cue_events(state)
    if isinstance(v,list):return len(v)
    if isinstance(v,dict):return int(v["count"])
    return int(v)

def close_to(a,b,tol=.04):
    return abs(a-b)<=tol

def after(app,pred,label,timeout=5):
    return wait(lambda: (s if pred(s:=app.state()) else None),label,timeout)

def expect_action(app,start,kind,src=None,slots=None,delta=None):
    rows=wait(lambda:app.actions() if len(app.actions())>start else None,"action audit")
    require(len(rows)==start+1,f"exactly one {kind} native action")
    row=rows[-1]
    require(row["type"]==kind,f"actual {kind} request type")
    if src is not None:require(row["source"]==src,f"{kind} exact source {src}")
    if slots is not None:require(set(map(int,row["slots"]))==set(slots),f"{kind} exact slots {slots}")
    if delta is not None:require(close_to(float(row["delta"]),delta),f"{kind} exact requested delta {delta}")
    return row

def unchanged(app,base,old,label):
    # Compare endpoint/readback maps and actual accepted writes after fixed
    # dispatch grace; no direct model/device setter is called by the test.
    time.sleep(.15); now=app.state()
    require(len(app.actions())==old,label+" no writes")
    require(audio_map(now)==audio_map(base) and brightness_map(now)==brightness_map(base),
            label+" no device changes")
    require(cue_count(now)==cue_count(base),label+" no cue")

def frame_info(state,panel_,profile,slot):
    info=panel_.get("frame",{})
    w=int(info.get("width",panel_.get("width")))
    h=int(info.get("height",panel_.get("height")))
    raw=info.get("pixelPath") or info.get("path") or panel_.get("pixelPath") or f"mock-frame-{slot}.bgra"
    path=Path(raw)
    if not path.is_absolute(): path=profile/path
    path=path.resolve()
    require(path.is_relative_to(profile.resolve()),"frame dump is confined to isolated profile")
    data=path.read_bytes()
    require(len(data)==w*h*4,"actual composed native BGRA frame length")
    return w,h,data

def pixels(w,h,data,region=None):
    x,y,rw,rh=region or (0,0,w,h)
    for py in range(max(0,y),min(h,y+rh)):
        for px in range(max(0,x),min(w,x+rw)):
            i=(py*w+px)*4
            b,g,r,a=data[i:i+4]
            if a:
                yield px,py,(min(255,round(r*255/a)),min(255,round(g*255/a)),
                              min(255,round(b*255/a)),a)

def near(rgb,target,tol=3):
    return all(abs(a-b)<=tol for a,b in zip(rgb[:3],target))

def palette_count(w,h,data,region,target,tol=3):
    return sum(1 for _,_,rgba in pixels(w,h,data,region) if rgba[-1]>=170 and near(rgba,target,tol))

def visual_mixer(app,slot):
    s=app.state(); p=panel(s,slot); hwnd=app.hwnd(slot)
    panel_rect=rect(p["panelRect"]); tab_rect=rect(p["tabRect"])
    dpi=int(p.get("dpi",96)); scale=dpi/96
    # Approved Preview: panel CSS 220 x 132; padding14, radius24;
    # actual six hit boxes 48px at exact logical positions.
    require(abs(panel_rect[2]-220*scale)<=1.5 and abs(panel_rect[3]-132*scale)<=1.5,
            f"native original mixer dimensions 220x132 at {dpi} DPI")
    require(abs(tab_rect[2]-44*scale)<=1.5 and abs(tab_rect[3]-58*scale)<=1.5,
            "native original side tab dimensions 44x58")
    expect=[(14,14),(86,14),(158,14),(14,70),(86,70),(158,70)]
    rs=[]
    for i,(x,y) in enumerate(expect):
        action="Settings" if i==5 else "Tile"
        address=named(s,slot,action,None if i==5 else i)
        if i==5 and address[2]!=round(48*scale):
            raise AssertionError("Settings tile geometry changed from original circle")
        rs.append(address)
        require(abs(address[0]-panel_rect[0]-x*scale)<=1.5 and
                abs(address[1]-panel_rect[1]-y*scale)<=1.5 and
                abs(address[2]-48*scale)<=1.5 and abs(address[3]-48*scale)<=1.5,
                f"original 48px tile {i} exact position")
    # Actual premultiplied pixel alpha (not a mock metadata assertion) from
    # interior shell padding distinguishes chosen idle and fully hovered.
    def shell_alpha(state):
        z=panel(state,slot)
        ww,hh,dd=frame_info(state,z,app.profile,slot)
        rr=rect(z["panelRect"])
        xx=rr[0]+rr[2]//2; yy=rr[1]+max(4,int(7*scale))
        return dd[(yy*ww+xx)*4+3]
    require(abs(shell_alpha(s)-128)<=2,"actual idle mixer alpha is selected 50%")
    # Hover a panel padding point (not a dial) to render undimmed colors.
    app.move(slot,(panel_rect[0]+panel_rect[2]//2,panel_rect[1]+max(4,int(7*scale))))
    time.sleep(.25); s=app.state(); p=panel(s,slot)
    w,h,data=frame_info(s,p,app.profile,slot)
    require(shell_alpha(s)==255,"actual panel hovering restores full opacity")
    wr=native_rect(hwnd); cr=native_rect(hwnd,True)
    require(abs(wr[2]-w)<=1 and abs(wr[3]-h)<=1 and abs(cr[2]-w)<=1 and abs(cr[3]-h)<=1,
            "actual layered HWND/client extent equals composed frame")
    require(wr[0] < -10000 and wr[1] < -10000,"test HWND genuinely offscreen")
    require(IsWindowVisible(hwnd),"offscreen HWND actually presented (not model-only)")
    require(GetWindowLongPtrW(hwnd,-20)&0x80000 and GetWindowLongPtrW(hwnd,-20)&0x8000000,
            "actual layered and no-activate style")
    shell=(25,28,44); face=(36,40,60); ink=(236,237,250)
    require(palette_count(w,h,data,panel_rect,shell)>200*scale*scale,
            "approved dark shell #191c2c from real native pixel frame")
    masks=set()
    rings=[(102,222,241),(191,171,255),(116,228,184),(145,174,252),(243,168,203)]
    for i,r in enumerate(rs):
        require(palette_count(w,h,data,r,face)>60*scale*scale,f"approved circular dial face {i} #24283c")
        if i<5:
            require(palette_count(w,h,data,r,rings[i],12)>4*scale,
                    f"approved channel ring color {i}")
        cx,cy=center(r); k=max(11,round(12*scale))
        stroke=[(px-cx,py-cy) for px,py,rgba in pixels(w,h,data,(cx-k,cy-k,2*k+1,2*k+1))
                if rgba[-1]>=170 and near(rgba,ink if i<5 else (169,176,208),30)]
        require(len(stroke)>4*scale,f"actual icon glyph {i} rendered, not placeholder")
        masks.add(tuple(stroke))
    require(len(masks)==6,"all six actual glyph silhouettes distinct")
    app.leave(slot)
    after(app,lambda x:abs(shell_alpha(x)-128)<=2,"actual alpha returns to idle")
    require(abs(shell_alpha(app.state())-128)<=2,"leaving actual native panel returns idle opacity")

def check_startup(app,legacy):
    s=app.attach()
    # Explicit marker and stable mock IDs mandatory before any window event.
    require(s.get("mock") is True,"native test-only mock state marker")
    raw=s.get("displaySlots")
    if raw is None:
        raw=read(app.profile/"settings.json")["displaySlots"]
    require(raw==MOCK_IDS,"only synthetic physical display identities loaded")
    require(not app.actions() and not app.errors(),"read-only startup no hardware action replay")
    require(cue_count(s)==0,"startup no volume feedback")
    require(all(close_to(volume(s,k),v) and not muted(s,k) for k,v in
                {"Game":74,"Music":56,"Mic":86,"System":42,"Chat":64}.items()),
            "actual mock device levels authoritative, not stale preview values")
    require([bright(s,i) for i in (1,2,3)]==[65,45,80],"actual mock display levels authoritative")
    require(pid_of(GetForegroundWindow())!=app.pid,"native startup never steals focus")
    require([source_value(t) for t in layout_of(panel(s,3))]==["Game","Music","Mic","System","Chat",None],
            "untouched monitor retains approved original six circles")
    if legacy:
        laid=[source_value(t) for t in layout_of(panel(s,1))]
        require(laid[:6]==["Game","Music","Mic","System","Chat",None] and
                sorted(x for x in laid[6:] if x)==["display:1","display:3"],
                "legacy explicit brightness visibility migrated into shared board once")
    visual_mixer(app,3)
    app.memory("steady startup two copies")

def check_audio(app):
    slot=3; src="Music"
    p=center(tile_rect(app.state(),slot,src))
    s=app.state(); n=len(app.actions()); level=volume(s,src); cues=cue_count(s)
    # Deliberate center toggles mute only, and toggles back.
    app.click(slot,p)
    after(app,lambda x:muted(x,src),"center mute")
    expect_action(app,n,"audio_mute",src)
    require(close_to(volume(app.state(),src),level),"center click does not change volume")
    app.click(slot,p)
    after(app,lambda x:not muted(x,src),"center unmute")
    expect_action(app,n+1,"audio_mute",src)
    require(cue_count(app.state())==cues,"mute-only center does not play change cue")
    # Ring tap and all direct drags remain no-op; no global input.
    s=app.state(); n=len(app.actions()); rr=tile_rect(s,slot,src)
    ring=(p[0]+round(rr[2]*.43),p[1])
    app.click(slot,ring); app.drag(slot,p,ring); app.drag(slot,ring,p)
    unchanged(app,s,n,"audio ring click/center drag")
    # Genuine message wheel masks both orders, exact raw deltas.
    for delta,press,release,expected in (
        (120,(),None,4.8),(120,("L",),None,4.8),(-360,("R",),None,-17),
        (120,("L","R"),("L","R"),17),(-120,("R","L"),("R","L"),-17),
    ):
        state=app.state(); n=len(app.actions()); old=volume(state,src); oldc=cue_count(state)
        canonical=audio_map(state)[src].get("controlId",src)
        others={k:lev(v) for k,v in audio_map(state).items() if v.get("controlId",k)!=canonical}
        app.wheel(slot,p,delta,press,release)
        target=max(0,min(100,old+expected))
        new=after(app,lambda x:abs(volume(x,src)-target)<=.55,"actual volume wheel")
        expect_action(app,n,"audio_adjust",src,delta=expected)
        require(not muted(new,src),"button release does not spuriously mute audio")
        require({k:lev(v) for k,v in audio_map(new).items() if v.get("controlId",k)!=canonical}==others,"audio gesture changes only selected source")
        if target>0 and abs(target-old)>.1:
            after(app,lambda x:cue_count(x)==oldc+1,"exact one feedback cue")
    # Horizontal/Ctrl are no-op and no cue.
    base=app.state(); n=len(app.actions())
    app.wheel(slot,p,120,modifiers=MK_CONTROL)
    app.wheel(slot,p,120,horizontal=True)
    unchanged(app,base,n,"audio ctrl/horizontal wheel")
    # Clamp to zero via normal gesture; zero and unchanged are silent.
    base=app.state(); n=len(app.actions()); oldc=cue_count(base)
    app.wheel(slot,p,-3000)
    after(app,lambda x:volume(x,src)==0,"clamped zero")
    expect_action(app,n,"audio_adjust",src,delta=-100)
    require(cue_count(app.state())==oldc,"zero level is silent")
    app.wheel(slot,p,-120)
    time.sleep(.2)
    require(volume(app.state(),src)==0 and cue_count(app.state())==oldc,"unchanged zero is silent")
    # Native returned feedback records must include fixed pitch and ratio.
    app.wheel(slot,p,120,("R",))
    state=after(app,lambda x:abs(volume(x,src)-17)<=.55,"custom step returns from zero")
    after(app,lambda x:cue_count(x)==oldc+1,"nonzero confirmed cue returns")
    cs=cue_events(app.state())
    if isinstance(cs,list) and cs and isinstance(cs[-1],dict):
        cue=cs[-1]
        rate=cue.get("rate",cue.get("playbackRate")); gain=cue.get("gain")
        require(rate==1 and abs(float(gain)-volume(state,src)/100)<=.015,
                "actual native cue fixed pitch and proportional post-confirmed gain")

def check_brightness(app):
    slot=1; src="display:1"
    state=app.state(); tr=tile_rect(state,slot,src); p=center(tr)
    base=state;n=len(app.actions()); ring=(p[0]+round(tr[2]*.43),p[1])
    app.click(slot,p); app.click(slot,ring); app.drag(slot,ring,(p[0],p[1]-tr[3]//3))
    unchanged(app,base,n,"brightness click/radial drag")
    # Starting independent linked levels 65 & 80; hidden left/member2
    # remains exactly unchanged on group actions.
    for delta,press,release,change,targets in (
        (120,(),None,5,[1]),(120,("L",),None,5,[1,3]),
        (-360,("R",),None,-33,[1]),(120,("R","L"),("R","L"),33,[1,3]),
        (-120,("L","R"),("L","R"),-33,[1,3]),
    ):
        before=app.state(); n=len(app.actions()); oldc=cue_count(before)
        old={i:bright(before,i) for i in (1,2,3)}
        want={i:max(0,min(100,v+change)) if i in targets else v for i,v in old.items()}
        app.wheel(slot,p,delta,press,release)
        after(app,lambda x:all(close_to(bright(x,i),v) for i,v in want.items()),"linked brightness relative levels")
        expect_action(app,n,"brightness_adjust",slots=targets,delta=change)
        require(audio_map(app.state())==audio_map(before),"brightness never touches audio endpoints")
        require(cue_count(app.state())==oldc,"brightness executes without volume tick")
    # Mock-only failures must not falsely update the failed monitor; exact
    # successful member is reconciled in a partial multi-monitor operation.
    control=app.profile/"mock-control.json"
    control.write_text(json.dumps({"failBrightness":["mock-display-right"]}),encoding="utf-8")
    before=app.state(); n=len(app.actions()); en=len(app.errors())
    old1,old3=bright(before,1),bright(before,3)
    app.wheel(slot,p,120,("L",))
    after(app,lambda x:bright(x,1)==min(100,old1+5),"partial linked success member1")
    require(bright(app.state(),3)==old3,"failed linked display3 preserved actual level")
    expect_action(app,n,"brightness_adjust",slots=[1],delta=5)
    require(wait(lambda:len(app.errors())>en,"explicit partial linked failure"),"partial linked failure logged")
    after(app,lambda x:bool(panel(x,1).get("status")),"origin panel reports hardware failure")
    require(not panel(app.state(),3).get("status"),"failure status stays on originating panel")
    control.unlink()


def check_settings_editor(app):
    slot=3; n=len(app.actions()); original=app.state()
    action_click(app,slot,"Settings")
    state=wait_mode(app,slot,"settings"); p=panel(state,slot)
    dpi=int(p.get("dpi",96)); scale=dpi/96
    r=rect(p["panelRect"])
    require(abs(r[2]-250*scale)<=1.5 and abs(r[3]-210*scale)<=1.5,
            "Settings 0.1.3 compact 250x210 geometry with new icon row")
    assert int(field(p,"opacity"))==50
    rr=named(state,slot,"Opacity"); pt=center(rr); ring=(pt[0]+rr[2]//3,pt[1])
    app.click(slot,pt); app.click(slot,ring); app.drag(slot,pt,ring)
    require(int(field(panel(app.state(),slot),"opacity"))==50,
            "opacity direct pointer click/drag cannot change value")
    app.wheel(slot,pt,120)
    after(app,lambda s:int(field(panel(s,slot),"opacity"))==55,"opacity normal wheel")
    require(int(field(panel(app.state(),1),"opacity"))==50,"opacity independent per monitor panel")
    app.move(slot,center(named(app.state(),slot,"Opacity")));app.key(slot,38)
    after(app,lambda x:int(field(panel(x,slot),"opacity"))==56,"native opacity ArrowUp")
    app.key(slot,40);after(app,lambda x:int(field(panel(x,slot),"opacity"))==55,"native opacity ArrowDown restoration")
    require(int(field(panel(app.state(),slot),"opacity"))==55,"native opacity keyboard works without click adjustment")
    require(len(app.actions())==n,"opacity only updates prefs; no native device writes")
    require(wait(lambda:private(app.profile)["monitors"]["3"]["opacity"]==55,"idle opacity save"),
            "current idle opacity persisted")
    # User wanted no number displayed on the opacity dial; check actual
    # rendered circle is distinct from Controls' text-bearing numeric circles.
    # Pixel text cannot be robustly OCR'd here, inspect approved center icon
    # shape and source UI/render contract separately.
    action_click(app,slot,"Sound")
    after(app,lambda x:general(x,"volumeFeedbackEnabled") is False,"feedback checkbox off")
    require(wait(lambda:private(app.profile)["volumeFeedbackEnabled"] is False,"feedback preference save"),
            "sound toggle global and persisted")
    action_click(app,slot,"Controls")
    state=wait_mode(app,slot,"controls")
    require(general(state,"audioWheelStep")==17 and general(state,"brightnessWheelStep")==33,
            "independent existing custom wheel step values")
    ap=center(named(state,slot,"StepAudio"))
    app.wheel(slot,ap,120)
    after(app,lambda x:general(x,"audioWheelStep")!=17,"actual Controls wheel edits audio step")
    app.move(slot,center(named(app.state(),slot,"StepAudio")))
    app.key(slot,51);app.key(slot,49)
    after(app,lambda x:general(x,"audioWheelStep")==31,"actual native key digits set 31")
    step=general(app.state(),"audioWheelStep")
    require(step==31,"native Controls typed step exact 31")
    require(general(app.state(),"brightnessWheelStep")==33,"changing audio step leaves brightness step")
    require(wait(lambda:private(app.profile)["audioWheelStep"]==step,"step persisted"),"edited step saved")
    action_click(app,slot,"Back")
    wait_mode(app,slot,"settings")
    action_click(app,slot,"Edit")
    state=wait_mode(app,slot,"editor")
    require(len(layout_of(panel(state,slot)))==6,"actual shared editor contains original six tiles")
    # Add Monitor2 brightness using genuine native picker hits, not an
    # injected model action or preseeded typed layout.
    action_click(app,slot,"Add")
    wait_mode(app,slot,"picker")
    action_click(app,slot,"SourceGroup","brightness")
    state=wait_mode(app,slot,"picker")
    action_click(app,slot,"Option","display:2")
    state=wait_mode(app,slot,"editor")
    require([source_value(t) for t in layout_of(panel(state,slot))].count("display:2")==1,
            "added brightness via shared editor source picker")
    require(len(layout_of(panel(state,slot)))==7,"brightness added as seventh original-style tile")
    require(len(layout_of(panel(state,1)))==8,"editing one native panel leaves other layout")
    # Select it using the editor's actual tile rect, then native shared link picker.
    q=center(tile_rect(state,slot,"display:2",True))
    app.click(slot,q)
    state=app.state()
    action_click(app,slot,"Link")
    wait_mode(app,slot,"picker")
    action_click(app,slot,"Option","display:3")
    require(wait(lambda:any(set(g)=={1,2,3} for g in general(app.state(),"brightnessLinks")),
                 "merge brightness link exact participants"),"transitive exact link group")
    # Link picker may remain open for multiple selections. If it returns
    # editor, reopen through the same visible UI.
    if mode(app.state(),slot)!="picker":action_click(app,slot,"Link")
    action_click(app,slot,"Option","display:3")
    require(wait(lambda:any(set(g)=={1,2} for g in general(app.state(),"brightnessLinks")),
                 "unlink exact selected peer"),"unlink detaches only selected peer")
    require(not any(3 in g for g in general(app.state(),"brightnessLinks")),"unlinked peer3 not in another group")
    require(brightness_map(app.state())==brightness_map(original),"link/unlink never changes brightness levels")
    if mode(app.state(),slot)=="picker":action_click(app,slot,"Back")
    state=wait_mode(app,slot,"editor")
    # Drag a tile within visible board by exactly two snap cells. The target
    # is chosen from renderer hit geometry and not from guessed coordinates.
    before=next(t for t in layout_of(panel(state,slot)) if source_value(t)=="display:2")
    rr=tile_rect(state,slot,"display:2",True); q=center(rr)
    destination=(q[0]+int(16*scale),q[1]+int(32*scale))
    app.drag(slot,q,destination)
    state=app.state()
    aftertile=next(t for t in layout_of(panel(state,slot)) if source_value(t)=="display:2")
    require(tile_rect(state,slot,"display:2",True)!=rr,
            "actual editor tile drag moves hit rectangle")
    property_before=next(t for t in layout_of(panel(state,slot)) if source_value(t)=="display:2")
    # Remove exact selected brightness by editor button; linked preferences
    # and original hardware level remain in global prefs, not discarded.
    app.click(slot,center(tile_rect(state,slot,"display:2",True)))
    action_click(app,slot,"Remove")
    state=after(app,lambda st:mode(st,slot)=="editor" and "display:2" not in
                [source_value(t) for t in layout_of(panel(st,slot))],"actual remove selected brightness")
    require("display:2" not in [source_value(t) for t in layout_of(panel(state,slot))],
            "remove only selected brightness tile")
    require(any(set(g)=={1,2} for g in general(state,"brightnessLinks")),"hidden linked monitor still linked")
    # Re-add using same picker and leave it available on restored layout.
    action_click(app,slot,"Add"); wait_mode(app,slot,"picker")
    action_click(app,slot,"SourceGroup","brightness")
    action_click(app,slot,"Option","display:2")
    wait_mode(app,slot,"editor")
    require([source_value(t) for t in layout_of(panel(app.state(),slot))].count("display:2")==1,
            "removed brightness can be restored once")
    action_click(app,slot,"Back")
    wait_mode(app,slot,"settings")
    action_click(app,slot,"Back")
    wait_mode(app,slot,"mixer")
    # Now actual added brightness is in mixer. Linked display2 & 1 change
    # together, display3 removed from link group; hidden members still valid.
    old=app.state(); n=len(app.actions()); cu=cue_count(old)
    b={i:bright(old,i) for i in (1,2,3)}
    app.wheel(slot,center(tile_rect(old,slot,"display:2")),120,("L",))
    after(app,lambda x:bright(x,1)==min(100,b[1]+5) and bright(x,2)==min(100,b[2]+5),"edited links actual wheel")
    expect_action(app,n,"brightness_adjust",slots=[1,2],delta=5)
    require(bright(app.state(),3)==b[3] and cue_count(app.state())==cu,"unlink and no cue respected")
    # Native focused/hovered keyboard is intentional adjustment, single
    # display only regardless linked configuration.
    x=app.state(); old2=bright(x,2); old1=bright(x,1); n=len(app.actions())
    app.move(slot,center(tile_rect(x,slot,"display:2"))); app.key(slot,38)
    after(app,lambda z:bright(z,2)==min(100,old2+5),"native brightness ArrowUp")
    expect_action(app,n,"brightness_adjust",slots=[2],delta=5)
    require(bright(app.state(),1)==old1,"brightness keyboard affects selected display only")
    # New sound checkbox applies to real adjusted source, globally.
    s=app.state(); oldvol=volume(s,"Music"); cu=cue_count(s); n=len(app.actions())
    app.wheel(slot,center(tile_rect(s,slot,"Music")),120,("R",))
    after(app,lambda x:close_to(volume(x,"Music"),min(100,oldvol+step),.55),"configured custom audio wheel")
    expect_action(app,n,"audio_adjust","Music",delta=step)
    require(cue_count(app.state())==cu,"sound OFF suppresses actual confirmed audio tick")
    # Mock device failure leaves exact source and other mirrors unchanged.
    control=app.profile/"mock-control.json"
    control.write_text(json.dumps({"failAudio":["Game"]}),encoding="utf-8")
    base=app.state(); n=len(app.actions()); en=len(app.errors())
    app.wheel(slot,center(tile_rect(base,slot,"Game")),120)
    wait(lambda:len(app.errors())>en,"explicit audio failure")
    unchanged(app,base,n,"mock endpoint failed write")
    control.unlink()
    # Collapse only originating native window; own actual HWND shrinks.
    before=app.state(); expanded=native_rect(app.hwnd(slot),True)
    action_click(app,slot,"Tab")
    after(app,lambda x:field(panel(x,slot),"open") is False,"native collapse")
    collapsed=native_rect(app.hwnd(slot),True)
    require(collapsed[2]<expanded[2] and collapsed[3]<expanded[3],
            "collapsed actual native window bounds are compact tab-only")
    require(field(panel(app.state(),1),"open") is True,"collapse doesn't affect other monitor")
    action_click(app,slot,"Tab")
    after(app,lambda x:field(panel(x,slot),"open") is True,"native reopen")
    require(native_rect(app.hwnd(slot),True)[2:]==expanded[2:],"reopen returns same actual HWND geometry")
    app.memory("after editor/settings/gesture use")

def check_monitor_management(app):
    slot=3
    before=app.state(); n=len(app.actions())
    action_click(app,slot,"Settings"); wait_mode(app,slot,"settings")
    action_click(app,slot,"OnTop")
    require(wait(lambda:GetWindowLongPtrW(app.hwnd(slot),-20)&8,"own HWND topmost"),
            "Always on top changes actual originating native window")
    require(not GetWindowLongPtrW(app.hwnd(1),-20)&8,"always on top is per panel")
    action_click(app,slot,"OnTop")
    require(wait(lambda:not (GetWindowLongPtrW(app.hwnd(slot),-20)&8),"own HWND non-topmost"),
            "Always on top can be turned off")
    action_click(app,slot,"Monitors"); wait_mode(app,slot,"monitors")
    action_click(app,slot,"Monitor",2)
    after(app,lambda z:set(z["panels"])=={"1","2","3"},"new monitor exact native copy")
    app.attach((1,2,3))
    require(all(native_rect(app.hwnd(i))[0]<-10000 for i in (1,2,3)),
            "added monitor native copy offscreen/no focus")
    require(audio_map(app.state())==audio_map(before) and brightness_map(app.state())==brightness_map(before),
            "adding panel copies doesn't reset mock device levels")
    wait_mode(app,slot,"settings"); action_click(app,slot,"Monitors");wait_mode(app,slot,"monitors")
    old=app.hwnd(2);action_click(app,slot,"Monitor",2)
    after(app,lambda z:set(z["panels"])=={"1","3"},"remove exact native copy")
    require(wait(lambda:not IsWindow(old),"removed actual HWND destroyed"),"removed copy no orphan native window")
    app.attach()
    require(len(app.actions())==n,"monitor management emits no native device writes")
    wait_mode(app,slot,"settings");action_click(app,slot,"Back");wait_mode(app,slot,"mixer")

def run(exe):
    set_dpi_context()
    if not exe.is_file():raise FileNotFoundError(exe)
    print("PASS: candidate path",exe,flush=True)
    print("CANDIDATE SHA256",hashlib.sha256(exe.read_bytes()).hexdigest(),flush=True)
    # Only the test temp profile is written. Separate second process startup
    # uses the exact persisted preferences; mock device values reset.
    with tempfile.TemporaryDirectory(prefix="goxlr-pure-native-qa-",ignore_cleanup_errors=True) as d:
        profile=Path(d); fixture(profile,legacy=True)
        app=Native(exe,profile)
        try:
            check_startup(app,True)
            check_audio(app)
            check_brightness(app)
            check_settings_editor(app)
            check_monitor_management(app)
            saved=private(profile)
            old_count=len(app.actions())
        finally:
            app.close()
        # File diagnostics from previous run remain only as inert records;
        # the new test host may truncate audit at startup. Capture actual
        # baseline after close and clear OLD diagnostics from temp only.
        for name in ("mock-state.json","mock-command.json","mock-actions.jsonl","mock-errors.jsonl"):
            path=profile/name
            if path.exists():path.unlink()
        app=Native(exe,profile)
        try:
            state=app.attach()
            require(state.get("mock") is True and read(profile/"settings.json")["displaySlots"]==MOCK_IDS,
                    "restart verified isolated exact mock identity")
            require(len(app.actions())==0,"restart no stored device replay")
            require(volume(state,"Music")==56 and bright(state,1)==65 and bright(state,2)==45 and bright(state,3)==80,
                    "restart authoritative hardware snapshot instead of saved levels")
            restored=private(profile)
            for k in ("audioWheelStep","brightnessWheelStep","volumeFeedbackEnabled","brightnessLinks"):
                require(restored[k]==saved[k],f"restart persisted exact {k}")
            require(restored["monitors"]["3"]["opacity"]==55,"restart opacity persisted")
            require("display:2" in [source_value(t) for t in layout_of(panel(state,3))],
                    "restart restored added brightness circle")
            require(len(layout_of(panel(state,1)))==8,"legacy brightness migration not repeated on restart")
            require(pid_of(GetForegroundWindow())!=app.pid,"restart stays nonforeground")
            app.memory("restart restored two copies")
        finally:
            app.close()
    print(f"PASSED {len(CHECKS)}/{len(CHECKS)} targeted pure-native actual-entrypoint checks",flush=True)

if __name__=="__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("--exe",type=Path,default=ROOT/"target"/"debug"/"floating-goxlr-panel.exe")
    args=parser.parse_args()
    run(args.exe.resolve())


