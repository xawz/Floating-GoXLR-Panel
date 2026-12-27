"""Focused regression of the actual native hover-popup lifetime.

Only the verified mock/offscreen/test child is launched. All input is
synthesized Win32 window-message dispatch to its exact known panel HWNDs
using pure_native_ui.Native. The native tooltip is never sent any input.
No physical mouse, user profile, device change, network or live GUI.
"""
from __future__ import annotations
import argparse
import ctypes as C
from ctypes import wintypes as W
from pathlib import Path
import hashlib
import tempfile
import time

from pure_native_ui import (
    Native, ROOT, fixture, require, CHECKS, api, U, K, LPARAM, WNDENUMPROC,
    EnumWindows, identity, pid_of, GetForegroundWindow, IsWindowVisible,
    IsWindow, GetWindowLongPtrW, native_rect, wait, after, panel, center,
    tile_rect, action_click, wait_mode, named, WM_CLOSE, set_dpi_context,
    audio_map, brightness_map, cue_count,
)

# Only inspect the exact mock PID. No application window is targeted based on
# its title alone and nothing is sent to a popup, even when owned by this test.
GetWindow=api(U,"GetWindow",W.HWND,W.HWND,W.UINT)
GW_OWNER=4
CLASS="FloatingGoXLRTooltipNative"

def popup_windows(app):
    rows=[]
    @WNDENUMPROC
    def cb(hwnd,_):
        if pid_of(hwnd)==app.pid:
            ident=identity(hwnd)
            if ident[1]==CLASS:
                rows.append({"hwnd":int(hwnd),"owner":int(GetWindow(hwnd,GW_OWNER) or 0),
                             "visible":bool(IsWindowVisible(hwnd)),"rect":native_rect(hwnd),
                             "style":int(GetWindowLongPtrW(hwnd,-20))})
        return True
    EnumWindows(cb,0)
    return rows

def current(app):
    app.state()
    return [t for t in popup_windows(app) if t["visible"]]

def popup_for(app,slot,label):
    owner=app.hwnd(slot)
    def ready():
        rows=current(app)
        return rows[0] if len(rows)==1 and rows[0]["owner"]==owner else None
    try:p=wait(ready,f"actual tooltip popup {label}",4.0)
    except AssertionError:
        print("tooltip candidates",popup_windows(app),flush=True)
        print("observed hover label",panel(app.state(),slot).get("tooltip"),flush=True)
        raise
    require(p["rect"][0] < -10000 and p["rect"][1] < -10000,
            label+" actual popup offscreen")
    require(p["rect"][2]>0 and p["rect"][3]>0,label+" bounded nonempty popup")
    require(p["style"]&0x80000 and p["style"]&0x8000000 and p["style"]&0x20 and p["style"]&0x80,
            label+" layered/noactivate/click-through styles")
    require(pid_of(GetForegroundWindow())!=app.pid,label+" no focus stealing")
    require(len(popup_windows(app))<=1,label+" no duplicate or orphan popups")
    return p

def hidden(app,label):
    wait(lambda:not current(app),"popup hide "+label,3.0)
    require(not current(app),"actual tooltip hidden "+label)
    require(len(popup_windows(app))<=1,"no leaked hidden tooltip "+label)

def hover(app,slot,source,expected=None):
    pt=center(tile_rect(app.state(),slot,source))
    app.move(slot,pt)
    expected=expected if expected is not None else source
    # The matching hover label belongs to actual native renderer state,
    # independent of the actual popup check that follows.
    after(app,lambda x:expected.lower() in str(panel(x,slot).get("tooltip","")).lower(),
          "exact renderer hover label "+expected)
    return pt,popup_for(app,slot,f"Monitor{slot} {source}")

def run(exe):
    set_dpi_context()
    print("CANDIDATE",hashlib.sha256(exe.read_bytes()).hexdigest(),flush=True)
    with tempfile.TemporaryDirectory(prefix="goxlr-tooltip-regression-",ignore_cleanup_errors=True) as d:
        profile=Path(d); fixture(profile,legacy=True); app=Native(exe,profile)
        try:
            start=app.attach()
            require(not current(app),"initial no tooltip HWND visible")
            require(not app.actions(),"startup no writes")
            # A quick pass must never create/leave an old delayed popup.
            brief=center(tile_rect(start,3,"Game"))
            app.move(3,brief); time.sleep(.08)
            require(not current(app),"tooltip hover delay honored")
            app.leave(3); time.sleep(.6)
            hidden(app,"cancel before hover delay")
            # Repeated hover activation and steady timer updates test actual
            # window lifetime, not just the renderer's label.
            game,first=hover(app,3,"Game")
            require(first["owner"]==app.hwnd(3),"actual popup owner identity")
            time.sleep(.9)
            p=popup_for(app,3,"same hover timer")
            require(first["hwnd"]==p["hwnd"],"same target timer updates reuse popup")
            app.move(3,(game[0]+1,game[1]+1))
            p=popup_for(app,3,"within same dial")
            require(first["hwnd"]==p["hwnd"],"motion within same target retains popup")
            # Move between labels without intermediate leave, then leave.
            _,p=hover(app,3,"Music")
            require(p["owner"]==first["owner"],"one owner survives label change")
            app.leave(3); hidden(app,"mouse leave")
            # Alternate actual monitor owners repeatedly. Each old owner's
            # hover is left exactly as with ordinary pointer movement.
            for i in range(8):
                slot=1 if i%2==0 else 3
                old=3 if slot==1 else 1
                app.leave(old)
                hidden(app,f"cycle {i} previous monitor")
                hover(app,slot,("Music","Mic","Chat","Game")[i%4])
                app.leave(slot)
                hidden(app,f"cycle {i} current monitor")
            # Different control/window sizes with pending and visible label.
            action_click(app,3,"Settings")
            state=wait_mode(app,3,"settings")
            app.move(3,center(named(state,3,"Opacity")))
            after(app,lambda z:"opacity" in str(panel(z,3).get("tooltip","")).lower(),
                  "settings opacity hover label")
            popup_for(app,3,"Settings opacity")
            # Open a different view via an actual control while popup
            # remains visible; renderer/owner/tooltip geometry changes.
            action_click(app,3,"Controls")
            state=wait_mode(app,3,"controls")
            app.move(3,center(named(state,3,"StepAudio")))
            popup_for(app,3,"Controls step")
            app.leave(3);hidden(app,"Controls leave")
            action_click(app,3,"Back");wait_mode(app,3,"settings")
            action_click(app,3,"Back");wait_mode(app,3,"mixer")
            # Removable owner: leave Monitor1's popup visible while operating
            # the controls on other mock window (test-only direct messages).
            oldowner=app.hwnd(1)
            action_click(app,3,"Settings");wait_mode(app,3,"settings")
            action_click(app,3,"Monitors");wait_mode(app,3,"monitors")
            app.leave(3);hidden(app,"before owner removal")
            _,active=hover(app,1,"Music")
            # Remove 1 through actual native monitor picker (no device writes).
            require(active["owner"]==oldowner,"removable panel really owns visible tooltip before removal")
            action_click(app,3,"Monitor",1)
            after(app,lambda z:set(z["panels"])=={"3"},"removed tooltip owner panel")
            require(wait(lambda:not IsWindow(oldowner),"removed owner actual HWND destroyed"),
                    "removed tooltip owner destroyed")
            require(not any(t["owner"]==oldowner for t in popup_windows(app)),
                    "no tooltip retained stale owner HWND")
            app.hwnds={3:app.hwnds[3]}
            wait_mode(app,3,"settings")
            action_click(app,3,"Back");wait_mode(app,3,"mixer")
            _,last=hover(app,3,"Chat")
            require(len(app.actions())==0 and len(app.errors())==0,"all hover operations no device writes")
            end=app.state()
            require(audio_map(end)==audio_map(start) and brightness_map(end)==brightness_map(start)
                    and cue_count(end)==cue_count(start),"hover lifetime untouched mock levels/cue")
            # Shutdown while actual popup visible. Must exit gracefully, not
            # crash in a window/common-controls destructor.
            hwnd=last["hwnd"]
            app.send(3,WM_CLOSE,pause=0)
            rc=app.proc.wait(timeout=6)
            require(rc==0,"native process exits gracefully while tooltip visible")
            require(not IsWindow(hwnd),"tooltip HWND destroyed at shutdown")
        finally:
            app.close()
    print(f"PASSED {len(CHECKS)}/{len(CHECKS)} focused actual native tooltip checks",flush=True)

if __name__=="__main__":
    ap=argparse.ArgumentParser()
    ap.add_argument("--exe",type=Path,default=ROOT/"target"/"release"/"floating-goxlr-panel.exe")
    args=ap.parse_args()
    run(args.exe.resolve())

