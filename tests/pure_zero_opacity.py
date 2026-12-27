"""Actual native mock/offscreen tests of fully transparent idle panels.

The fully transparent body cannot receive Win32 pointer messages reliably.
The host's test-only cursor file feeds the same physical-screen geometry
route as the actual polling fallback, with NO actual desktop pointer moves.
Regular control events go only to the isolated child's proven native HWND.
"""
from __future__ import annotations
import argparse
import hashlib
import json
import tempfile
import time
from pathlib import Path

from pure_native_ui import (
    ROOT, Native, fixture, require, CHECKS, panel, field, rect, named,
    center, action_click, wait_mode, after, wait, screen_point, native_rect,
    set_dpi_context, private, audio_map, brightness_map, cue_count,
    pid_of, GetForegroundWindow,
)

def raw_frame(app,slot):
    p=panel(app.state(),slot); info=p["frame"]
    width,height=int(info["width"]),int(info["height"])
    path=(app.profile/info["pixelPath"]).resolve()
    if not path.is_relative_to(app.profile.resolve()):
        raise AssertionError("unexpected non-isolated frame path")
    data=path.read_bytes()
    if len(data)!=width*height*4:
        raise ValueError("transient frame write")
    return p,width,height,data

def alpha_region(app,slot,name):
    p,w,h,data=raw_frame(app,slot)
    x,y,a,b=rect(p[name])
    if not a or not b:return []
    if x<0 or y<0 or x+a>w or y+b>h:raise AssertionError("invalid frame region")
    return [z for yy in range(y,y+b) for z in data[(yy*w+x)*4+3:(yy*w+x+a)*4:4]]

def body_alpha(app,slot):
    values=alpha_region(app,slot,"panelRect")
    return max(values,default=0)

def tab_alpha(app,slot):
    return max(alpha_region(app,slot,"tabRect"),default=0)

def alpha_wait(app,slot,target,label):
    def ready():
        try:return abs(body_alpha(app,slot)-target)<=1
        except (ValueError, OSError):return False
    wait(ready,label,4.0)
    require(abs(body_alpha(app,slot)-target)<=1,label)

def exactly_transparent(app,slot,label):
    def ready():
        try:return body_alpha(app,slot)==0
        except (OSError,ValueError):return False
    wait(ready,label,4.0)
    rgba=alpha_region(app,slot,"panelRect")
    require(bool(rgba) and all(a==0 for a in rgba),label)
    require(tab_alpha(app,slot)>0,"edge tab remains physically visible at opacity zero")

def cursor(app,point):
    # Atomic isolated fixture file write, never the OS Get/SetCursorPos.
    path=app.profile/"mock-cursor.json"
    tmp=app.profile/"mock-cursor.next.json"
    x,y=map(int,point)
    tmp.write_text(json.dumps({"x":x,"y":y}),encoding="utf-8")
    # Windows Rust read_to_string may briefly hold a handle without delete
    # share. Retry the isolated file's atomic replace, never modify live files.
    deadline=time.monotonic()+2
    while True:
        try:tmp.replace(path);break
        except PermissionError:
            if time.monotonic()>=deadline:raise
            time.sleep(.025)

def screen_bounds(app,slot,region="panelRect"):
    x,y,w,h=rect(panel(app.state(),slot)[region])
    sx,sy=screen_point(app.hwnd(slot),(x,y))
    return sx,sy,w,h

def inside(r,p):
    x,y,w,h=r
    return x<=p[0]<x+w and y<=p[1]<y+h

def exclusive_body_point(app,target):
    a=screen_bounds(app,target)
    others=[screen_bounds(app,i) for i in app.hwnds if i!=target]
    x,y,w,h=a
    for py in range(y+8,y+h-7,4):
        for px in range(x+8,x+w-7,4):
            q=(px,py)
            if not any(inside(o,q) for o in others):return q
    # Check closer to edge if legacy synthetic monitor windows overlap.
    for py in range(y+1,y+h-1):
        for px in range(x+1,x+w-1):
            q=(px,py)
            if not any(inside(o,q) for o in others):return q
    raise AssertionError("no exclusive mock body point; isolation fixture needs distinct coordinates")

def check_levels(app,before,start_count):
    after_state=app.state()
    require(audio_map(after_state)==audio_map(before) and
            brightness_map(after_state)==brightness_map(before),"opacity interactions untouched mock device levels")
    require(len(app.actions())==start_count and not app.errors(),"opacity interactions no device writes/errors")
    require(cue_count(after_state)==cue_count(before),"opacity interactions no sound cue")
    require(pid_of(GetForegroundWindow())!=app.pid,"opacity geometry wake never activated native window")

def check(app):
    before=app.attach()
    require(not app.actions(),"startup no writes")
    require(field(panel(before,1),"opacity")==50 and field(panel(before,3),"opacity")==50,
            "synthetic profile starts at prior 50% per panel")
    out=(-32000,-32000)
    # The mock file is intentionally absent during normal targeted window
    # messages; polling begins only after the actual idle zero is set.
    # Native keyboard Home reaches zero in Settings, while deliberate
    # interactive focus keeps panel visible until user leaves.
    action_click(app,1,"Settings"); state=wait_mode(app,1,"settings")
    pt=center(named(state,1,"Opacity"))
    app.move(1,pt); app.key(1,36)
    after(app,lambda s:int(field(panel(s,1),"opacity"))==0,"actual opacity Home to 0")
    require(int(field(panel(app.state(),1),"opacity"))==0,"opacity lower bound is actual zero")
    # Existing scroll behavior remains continuous/default; clamp both ends.
    app.wheel(1,pt,-1200)
    require(int(field(panel(app.state(),1),"opacity"))==0,"wheel at zero clamps to 0")
    app.wheel(1,pt,120)
    after(app,lambda s:int(field(panel(s,1),"opacity"))==5,"wheel from zero raises 5 points")
    app.wheel(1,pt,-120)
    after(app,lambda s:int(field(panel(s,1),"opacity"))==0,"wheel returns to zero")
    app.move(1,pt);app.key(1,38)
    after(app,lambda s:int(field(panel(s,1),"opacity"))==1,"keyboard ArrowUp from zero")
    app.key(1,40)
    after(app,lambda s:int(field(panel(s,1),"opacity"))==0,"keyboard ArrowDown returns to zero")
    app.key(1,35)
    after(app,lambda s:int(field(panel(s,1),"opacity"))==100,"keyboard End reaches 100")
    app.wheel(1,pt,1200)
    require(int(field(panel(app.state(),1),"opacity"))==100,"wheel at 100 clamps upper endpoint")
    app.move(1,pt);app.key(1,36)
    after(app,lambda s:int(field(panel(s,1),"opacity"))==0,"Home exact 0 again")
    alpha_wait(app,1,255,"focused native opacity dial remains visibly full even when idle=0")
    require(wait(lambda:private(app.profile)["monitors"]["1"]["opacity"]==0,"zero persisted"),
            "zero opacity saved, not normalized back to 30")
    action_click(app,1,"Back"); wait_mode(app,1,"mixer")
    cursor(app,out)
    app.leave(1);app.leave(3)
    exactly_transparent(app,1,"actual entire mixer body is transparent at idle 0")
    alpha_wait(app,3,128,"other monitor keeps its own 50% idle alpha")
    require(field(panel(app.state(),3),"opacity")==50,"opacity preference is per monitor")
    cursor(app,center(screen_bounds(app,1,"tabRect")));time.sleep(.65)
    exactly_transparent(app,1,"cursor over visible edge tab alone does not brighten hidden body")
    cursor(app,out)
    # The only stimulus here is test-only cursor position in PHYSICAL screen
    # coordinates. No WM_MOUSEMOVE, focus, click or other window message.
    q=exclusive_body_point(app,1)
    cursor(app,q)
    alpha_wait(app,1,255,"geometry polling wakes fully transparent open mixer at physical cursor position")
    alpha_wait(app,3,128,"geometry wake does not brighten another mixer")
    require(field(panel(app.state(),1),"opacity")==0,"geometry wake does not modify idle preference")
    # Hold the synthetic pointer inside over several poll periods. It must stay
    # awake without relying on a WindowMessage event from alpha=0 body.
    time.sleep(.65)
    require(body_alpha(app,1)==255,"geometry-only wake stays fully visible while pointer remains inside")
    cursor(app,out)
    exactly_transparent(app,1,"cursor exits actual native body, it returns to transparent")
    # Tab always exists and is clickable. Collapse must not resurrect a body
    # when cursor enters the old body rectangle; reopen only by explicit tab.
    expanded=native_rect(app.hwnd(1),True)
    action_click(app,1,"Tab")
    after(app,lambda s:field(panel(s,1),"open") is False,"actual collapsed zero-opacity panel")
    collapsed=native_rect(app.hwnd(1),True)
    require(collapsed[2]<expanded[2] and collapsed[3]<expanded[3],
            "collapsed zero-opacity native window is only the tab")
    require(tab_alpha(app,1)>0,"collapsed tab remains visible")
    cursor(app,q);time.sleep(.7)
    require(field(panel(app.state(),1),"open") is False,"synthetic cursor over former body never reopens collapsed panel")
    require(body_alpha(app,1)==0,"collapsed body remains absent")
    cursor(app,out)
    action_click(app,1,"Tab")
    after(app,lambda s:field(panel(s,1),"open") is True,"actual tab reopens zero-opacity panel")
    app.leave(1)
    exactly_transparent(app,1,"reopened panel retains zero idle")
    q=exclusive_body_point(app,1);cursor(app,q)
    alpha_wait(app,1,255,"reopened zero-opacity panel resumes geometry wake")
    cursor(app,out)
    exactly_transparent(app,1,"reopened panel dims to zero again")
    check_levels(app,before,0)

def run(exe):
    set_dpi_context()
    print("CANDIDATE",hashlib.sha256(exe.read_bytes()).hexdigest(),flush=True)
    with tempfile.TemporaryDirectory(prefix="goxlr-zero-opacity-",ignore_cleanup_errors=True) as d:
        profile=Path(d);fixture(profile,legacy=True);app=Native(exe,profile)
        try:check(app)
        finally:app.close()
        for name in ("mock-state.json","mock-command.json","mock-cursor.json","mock-actions.jsonl","mock-errors.jsonl"):
            p=profile/name
            if p.exists():p.unlink()
        app=Native(exe,profile)
        try:
            before=app.attach()
            require(field(panel(before,1),"opacity")==0 and field(panel(before,3),"opacity")==50,
                    "restart restores zero and independent other monitor opacity")
            require(field(panel(before,1),"open") is True,"restart restores open mixer")
            exactly_transparent(app,1,"restarted open mixer has exact zero idle pixels")
            cursor(app,exclusive_body_point(app,1))
            alpha_wait(app,1,255,"restarted zero idle mixer wakes via cursor geometry")
            cursor(app,(-32000,-32000))
            exactly_transparent(app,1,"restarted zero idle mixer dims correctly")
            check_levels(app,before,0)
        finally:app.close()
    print(f"PASSED {len(CHECKS)}/{len(CHECKS)} focused actual native zero opacity checks",flush=True)

if __name__=="__main__":
    p=argparse.ArgumentParser()
    p.add_argument("--exe",type=Path,default=ROOT/"target"/"release"/"floating-goxlr-panel.exe")
    run(p.parse_args().exe.resolve())

