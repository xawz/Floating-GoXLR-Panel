"""Targeted 0.1.3 native mock UI regression.

All window messages go only to proven offscreen mock child HWNDs. Cursor
polling is driven by the isolated mock-cursor.json fixture, NEVER the real
physical mouse. Startup is mock-only; no real Windows Run key writes or
hardware calls. Native icon resources are inspected as data, not executed.
"""
from __future__ import annotations
import argparse
import ctypes as C
from ctypes import wintypes as W
import hashlib
import json
from pathlib import Path
import struct
import tempfile
import time

from pure_native_ui import (
    ROOT, Native, fixture, require, CHECKS, panel, field, rect, named, hits,
    action_parts, action_click, wait_mode, mode, after, wait, center,
    tile_rect, screen_point, native_rect, set_dpi_context, private, api, K, U,
    identity, pid_of, GetForegroundWindow, audio_map, brightness_map, volume,
    muted, cue_count, WM_LBUTTONDOWN, WM_LBUTTONUP, MK_LBUTTON, pack_xy,
)
from pure_zero_opacity import (
    raw_frame, body_alpha, tab_alpha, alpha_region, alpha_wait,
    cursor, screen_bounds, exclusive_body_point, exactly_transparent,
)

OUT=(-32000,-32000)

def prefs(state,slot):
    return panel(state,slot)["layout"]

def value(state,slot,key):
    p=panel(state,slot)
    return p[key] if key in p else prefs(state,slot)[key]

def current_value(app,slot,key):
    return value(app.state(),slot,key)

def state_wait(app,slot,key,want,label):
    q=after(app,lambda s:value(s,slot,key)==want,label)
    require(value(q,slot,key)==want,label)
    return q

def has_source(app,slot,source):
    return any(x.get("source")==source for x in prefs(app.state(),slot)["layout"])

def choose_blank(state,slot):
    p=panel(state,slot);r=rect(p["panelRect"])
    # Only a truly blank body point: actual topmost rendered hit is
    # ScrollArea, not a dial, editor tile, opacity or visible control.
    x,y,w,h=r
    for yy in range(y+6,y+h-6,5):
        for xx in range(x+8,x+w-8,5):
            if not (x+18 <= xx <= x+w-18):continue
            candidates=[h for h in p["hits"] if (
              lambda a:a[0]<=xx<a[0]+a[2] and a[1]<=yy<a[1]+a[3]
            )(rect(h["rect"]))]
            if candidates and action_parts(candidates[-1]["action"])==("ScrollArea",None):
                return xx,yy
    raise AssertionError("no actual blank-panel drag area")

def cursor_target(app,slot,region):
    return center(screen_bounds(app,slot,region))

def actual_arrow_face_alpha(app,slot):
    # The tab hit rectangle includes the 17px transparent gap toward the
    # body. A full body shadow can overlap the gap even if its independent
    # arrow layer is truly zero. Probe the actual outer 27px arrow face
    # center, well beyond that shadow, not max alpha over the hit rectangle.
    p,w,h,data=raw_frame(app,slot)
    x,y,a,b=rect(p["tabRect"])
    edge=p["edge"]
    if edge=="left":a-=17
    elif edge=="right":x+=17;a-=17
    elif edge=="top":b-=17
    else:y+=17;b-=17
    xx,yy=x+a//2,y+b//2
    return max(data[(py*w+px)*4+3] for py in range(yy-2,yy+3) for px in range(xx-2,xx+3))
def real_tab_alpha_wait(app,slot,want,label,tolerance=1):
    def ready():
        try:
            exp=round(float(panel(app.state(),slot)["visibleArrowOpacity"])*255/100)
            return abs(exp-want)<=tolerance and abs(actual_arrow_face_alpha(app,slot)-want)<=tolerance
        except (OSError,ValueError,KeyError):return False
    wait(ready,label,4.0)
    require(abs(actual_arrow_face_alpha(app,slot)-want)<=tolerance,label)

def no_io(app,baseline,n,c,label):
    state=app.state()
    require(len(app.actions())==n and not app.errors(),label+" no native hardware audit")
    require(audio_map(state)==audio_map(baseline) and brightness_map(state)==brightness_map(baseline),label+" no mock level changes")
    require(cue_count(state)==c,label+" no audio cue")
    require(pid_of(GetForegroundWindow())!=app.pid,label+" no activation")

def layout_snapshot(state,slot):
    p=prefs(state,slot)
    return p["layout"],p["canvasLayout"]

def verify_icon_resource(exe):
    # Resource-only load: Windows will not run the candidate or its imports.
    load=api(K,"LoadLibraryExW",W.HMODULE,W.LPCWSTR,W.HANDLE,W.DWORD)
    free=api(K,"FreeLibrary",W.BOOL,W.HMODULE)
    enum_cb=C.WINFUNCTYPE(W.BOOL,W.HMODULE,C.c_void_p,C.c_void_p,C.c_ssize_t)
    enum=api(K,"EnumResourceNamesW",W.BOOL,W.HMODULE,C.c_void_p,enum_cb,C.c_ssize_t)
    find=api(K,"FindResourceW",W.HRSRC,W.HMODULE,C.c_void_p,C.c_void_p)
    size=api(K,"SizeofResource",W.DWORD,W.HMODULE,W.HRSRC)
    loadres=api(K,"LoadResource",W.HGLOBAL,W.HMODULE,W.HRSRC)
    lock=api(K,"LockResource",C.c_void_p,W.HGLOBAL)
    module=load(str(exe),None,0x22)
    if not module:raise C.WinError(C.get_last_error())
    try:
        names=[]
        @enum_cb
        def on_name(_,typ,name,param):
            v=int(name or 0)
            if 0<v<=65535:names.append(v)
            return True
        enum(module,C.c_void_p(14),on_name,0)
        require(1 in names,"release executable includes actual RT_GROUP_ICON resource id1")
        def read_resource(name,kind):
            handle=find(module,C.c_void_p(name),C.c_void_p(kind))
            if not handle:raise C.WinError(C.get_last_error())
            length=size(module,handle); blob=loadres(module,handle); ptr=lock(blob)
            if not ptr or not length:raise AssertionError("empty release icon resource")
            return C.string_at(ptr,length)
        groups=[]
        for name in names:
            raw=read_resource(name,14)
            reserved,kind,count=struct.unpack_from("<HHH",raw)
            require(reserved==0 and kind==1 and count>=1 and len(raw)>=6+count*14,
                    "native icon group metadata valid")
            images=[]
            for i in range(count):
                wid,hei,cols,res,planes,bits,n,id_=struct.unpack_from("<BBBBHHIH",raw,6+i*14)
                blob=read_resource(id_,3)
                require(n==len(blob) and n>0,"actual compiled icon image payload nonempty/exact")
                images.append((wid or 256,hei or 256,hashlib.sha256(blob).hexdigest()))
            groups.append((name,images))
        print("ACTUAL PE ICON RESOURCES",groups,flush=True)
        return groups
    finally:free(module)

def run(exe):
    set_dpi_context()
    print("CANDIDATE",hashlib.sha256(exe.read_bytes()).hexdigest(),flush=True)
    verify_icon_resource(exe)
    with tempfile.TemporaryDirectory(prefix="goxlr-native-new-013-",ignore_cleanup_errors=True) as d:
        profile=Path(d);fixture(profile,legacy=True)
        app=Native(exe,profile)
        try:
            initial=app.attach()
            check_013(app,initial)
        finally:app.close()
        for name in ("mock-state.json","mock-command.json","mock-cursor.json","mock-actions.jsonl","mock-errors.jsonl"):
            p=profile/name
            if p.exists():p.unlink()
        app=Native(exe,profile)
        try:
            initial=app.attach()
            check_restart_013(app,initial)
        finally:app.close()
    print(f"PASSED {len(CHECKS)}/{len(CHECKS)} focused 0.1.3 actual native checks",flush=True)


def cursor_buttons(app,point,buttons=0):
    path=app.profile/"mock-cursor.json"
    nxt=app.profile/"mock-cursor.next.json"
    nxt.write_text(json.dumps({"x":int(point[0]),"y":int(point[1]),"buttons":buttons}),encoding="utf-8")
    deadline=time.monotonic()+2
    while True:
        try:nxt.replace(path);return
        except PermissionError:
            if time.monotonic()>=deadline:raise
            time.sleep(.025)

def click_with_cursor(app,slot,action,arg=None):
    # Match mock physical pointer geometry to the actual client hit when
    # interacting in auto-fold/zero modes, rather than contradictory inputs.
    r=named(app.state(),slot,action,arg); q=center(r)
    cursor_buttons(app,screen_point(app.hwnd(slot),q))
    app.click(slot,q)

def select_opacity(app,slot,target,num):
    sel="OpacityTargetBody" if target=="body" else "OpacityTargetArrow"
    action_click(app,slot,sel)
    st=after(app,lambda z:str(panel(z,slot).get("opacityTarget","")).lower()==target,
             "actual opacity selector "+target)
    require(str(panel(st,slot)["opacityTarget"]).lower()==target,"selected target is "+target)
    q=center(named(app.state(),slot,"Opacity"))
    app.move(slot,q);app.key(slot,36)  # Home ->0
    key="opacity" if target=="body" else "arrowOpacity"
    state_wait(app,slot,key,0,f"actual {target} opacity selector Home to zero")
    if num==100:
        app.key(slot,35)
    elif num:
        app.wheel(slot,q,num*25)
    state_wait(app,slot,key,num,f"actual {target} opacity setting {num}")
    return q

def virtual_origin(state,slot):
    # Independent computation from the fixed synthetic display topology
    # used by the host, current rendered frame extent and saved docking.
    # No live monitor mapping or physical pointer necessary.
    dx,dy,dw,dh={1:(0,0,2560,1440),2:(-1920,0,1920,1080),3:(2560,0,2560,1440)}[slot]
    p=panel(state,slot); cfg=prefs(state,slot)
    fw,fh=p["frame"]["width"],p["frame"]["height"]
    edge,offset=cfg["edge"],cfg["offset"]
    cx=min(dx+dw-fw,max(dx,dx+round(dw*offset-fw/2)))
    cy=min(dy+dh-fh,max(dy,dy+round(dh*offset-fh/2)))
    return {"left":(dx,cy),"right":(dx+dw-fw,cy),"top":(cx,dy),"bottom":(cx,dy+dh-fh)}[edge]

def dock_from_blank(app,slot,target_virtual,edge,offset):
    state=app.state(); q=choose_blank(state,slot)
    vx,vy=virtual_origin(state,slot)
    end=(target_virtual[0]-vx,target_virtual[1]-vy)
    # A single genuine client move beyond the drag threshold gives an exact
    # virtual screen destination, without a stale coordinate transform in a
    # second "move after dock" event.
    app.move(slot,q)
    app.send(slot,WM_LBUTTONDOWN,MK_LBUTTON,pack_xy(*q))
    app.move(slot,end,MK_LBUTTON)
    app.send(slot,WM_LBUTTONUP,0,pack_xy(*end))
    state_wait(app,slot,"edge",edge,f"actual blank-panel LMB drag docks {edge}")
    require(abs(current_value(app,slot,"offset")-offset)<.03,f"actual {edge} docking offset matches target")
    require(wait(lambda:private(app.profile)["monitors"][str(slot)]["edge"]==edge,"persisted native dock"),
            "native blank-panel docking persisted")

def check_drag_control(app,initial):
    slot=3; original=layout_snapshot(initial,slot); n=len(app.actions())
    require(current_value(app,slot,"edge")=="right","old docking retained")
    blank=choose_blank(app.state(),slot)
    app.click(slot,blank)
    require(current_value(app,slot,"edge")=="right","blank click alone does not dock")
    dock_from_blank(app,slot,(2560+1280,2),"top",.5)
    require(rect(panel(app.state(),slot)["tabRect"])[2:] == (58,44),"horizontal top docking rotates actual tab geometry")
    dock_from_blank(app,slot,(2561,720),"left",.5)
    require(rect(panel(app.state(),slot)["tabRect"])[2:] == (44,58),"left docking restores vertical actual tab geometry")
    require(current_value(app,1,"edge")=="right","moving right panel does not dock other monitor")
    require(layout_snapshot(app.state(),slot)==original,"native whole-panel docking preserves exact tile layout")
    # Drag from an audio tile never changes panel edge, volume or mute.
    state=app.state(); q=center(tile_rect(state,slot,"Music"))
    app.drag(slot,q,(q[0]+100,q[1]+75))
    no_io(app,initial,n,cue_count(initial),"tile drag")
    require(current_value(app,slot,"edge")=="left","audio tile drag does not dock panel")
    # Mouse wheel still follows original audio adjustment and exact source.
    old=app.state(); n=len(app.actions()); oldvol=volume(old,"Music")
    app.wheel(slot,q,120)
    after(app,lambda s:abs(volume(s,"Music")-(oldvol+4.8))<.01,"actual original audio wheel retained")
    rows=wait(lambda:app.actions() if len(app.actions())>n else None,"audio wheel audit")
    require(len(rows)==n+1 and rows[-1]["type"]=="audio_adjust" and rows[-1]["source"]=="Music",
            "ordinary wheel still adjusts exactly one audio source")
    require(current_value(app,slot,"edge")=="left","wheel never re-docks panel")
    action_click(app,slot,"Settings");state=wait_mode(app,slot,"settings")
    pt=center(named(state,slot,"Opacity"))
    opacity=current_value(app,slot,"opacity")
    app.drag(slot,pt,(pt[0]+55,pt[1]+32))
    require(current_value(app,slot,"edge")=="left" and current_value(app,slot,"opacity")==opacity,
            "opacity dial drag remains harmless")
    # Explicit opacity wheel and editor selection still intact.
    app.wheel(slot,pt,120)
    state_wait(app,slot,"opacity",opacity+5,"ordinary opacity wheel remains functional")
    app.wheel(slot,pt,-120)
    state_wait(app,slot,"opacity",opacity,"restore original body opacity")
    # Actual editor drag moves tile only, not panel. Reset recreates the
    # original default snap positions (this copy is the default six).
    action_click(app,slot,"Edit");state=wait_mode(app,slot,"editor")
    r=tile_rect(state,slot,"Game",True);q=center(r)
    app.drag(slot,q,(q[0],q[1]+112))
    afterstate=after(app,lambda s:tile_rect(s,slot,"Game",True)!=r,"editor move actual tile")
    require(current_value(app,slot,"edge")=="left","editor tile drag never docks panel")
    require(layout_snapshot(afterstate,slot)!=original,"editor tile positioning remains functional")
    # Restore via original drag position, not Reset (which may intentionally
    # choose a different canvas row count from a saved custom profile).
    now=center(tile_rect(app.state(),slot,"Game",True))
    app.drag(slot,now,q)
    after(app,lambda s:layout_snapshot(s,slot)==original,"restore exact original editor tile layout")
    require(layout_snapshot(app.state(),slot)==original,"existing tile layout restored")
    action_click(app,slot,"Back");wait_mode(app,slot,"settings")

def check_opacity_and_auto(app):
    slot=3; s=app.state(); initial_levels=s; n=len(app.actions()); c=cue_count(s)
    pr=rect(panel(s,slot)["panelRect"])
    require(pr[2:]==(250,210),"new Settings icon row preserves compact native 250x210 geometry")
    rows=[named(s,slot,a) for a in ("AutoFold","OpacityTargetBody","OpacityTargetArrow","StartAtLogin")]
    require(all(r[2:]==(44,44) for r in rows) and all(r[1]==rows[0][1] for r in rows),
            "four new Settings options share one compact 44px icon row")
    require(all(rows[i][0]+rows[i][2]<=rows[i+1][0] for i in range(3)),
            "four new Settings hit regions never overlap")
    require(named(s,slot,"Opacity")[2:]==(84,84),"approved opacity dial retains original 84px size")
    require(current_value(app,slot,"opacity")==50 and current_value(app,slot,"arrowOpacity")==70,
            "legacy body 50% and default independent arrow 70%")
    require(current_value(app,slot,"autoFold") is False,"legacy optional auto fold is off")
    select_opacity(app,slot,"arrow",0)
    require(current_value(app,slot,"opacity")==50,"arrow opacity adjustment leaves body preference")
    require(private(app.profile)["monitors"]["3"]["arrowOpacity"]==0,
            "zero arrow opacity persisted separately")
    select_opacity(app,slot,"body",0)
    require(current_value(app,slot,"arrowOpacity")==0,"body opacity adjustment leaves arrow preference")
    require(current_value(app,1,"opacity")==50 and current_value(app,1,"arrowOpacity")==70,
            "both opacity choices remain per monitor")
    action_click(app,slot,"Back");wait_mode(app,slot,"mixer")
    cursor_buttons(app,OUT);app.leave(slot);app.leave(1)
    alpha_wait(app,slot,0,"actual body idle alpha zero")
    real_tab_alpha_wait(app,slot,0,"actual arrow idle alpha zero independently")
    require(all(z==0 for z in alpha_region(app,slot,"panelRect")) and
            all(z==0 for z in alpha_region(app,slot,"tabRect")),
            "both body and arrow physically transparent at idle")
    # Transparent tab wake is independent even with autoFold OFF.
    cursor_buttons(app,cursor_target(app,slot,"tabRect"))
    real_tab_alpha_wait(app,slot,255,"zero arrow wakes from physical cursor entering tab (no WM_MOUSEMOVE)")
    alpha_wait(app,slot,0,"tab-only wake leaves zero body invisible")
    require(current_value(app,slot,"open") is True,"disabled auto fold preserves open state")
    cursor_buttons(app,OUT)
    real_tab_alpha_wait(app,slot,0,"zero arrow dims after cursor exits")
    cursor_buttons(app,exclusive_body_point(app,slot))
    alpha_wait(app,slot,255,"zero body geometry wake retained")
    real_tab_alpha_wait(app,slot,0,"body wake does not brighten arrow")
    alpha_wait(app,1,128,"other monitor's 50% idle alpha unchanged")
    real_tab_alpha_wait(app,1,179,"other monitor's 70% arrow alpha remains")
    # Both transparent panel controls are reachable from geometry wake.
    click_with_cursor(app,slot,"Settings");wait_mode(app,slot,"settings")
    click_with_cursor(app,slot,"AutoFold")
    state_wait(app,slot,"autoFold",True,"optional native auto fold enabled")
    require(private(app.profile)["monitors"]["3"]["autoFold"] is True,"auto fold preference persisted")
    cursor_buttons(app,OUT);app.leave(slot);time.sleep(.8)
    require(mode(app.state(),slot)=="settings" and current_value(app,slot,"open") is True,
            "auto fold never closes active Settings")
    # Editor is protected while editing outside its region too.
    cursor_buttons(app,exclusive_body_point(app,slot))
    alpha_wait(app,slot,255,"zero settings body wakes")
    click_with_cursor(app,slot,"Edit");wait_mode(app,slot,"editor")
    cursor_buttons(app,OUT);app.leave(slot);time.sleep(.8)
    require(mode(app.state(),slot)=="editor" and current_value(app,slot,"open") is True,
            "auto fold never closes active editor")
    cursor_buttons(app,exclusive_body_point(app,slot))
    click_with_cursor(app,slot,"Back");wait_mode(app,slot,"settings")
    click_with_cursor(app,slot,"Back");wait_mode(app,slot,"mixer")
    cursor_buttons(app,exclusive_body_point(app,slot))
    alpha_wait(app,slot,255,"auto fold panel remains open in body")
    time.sleep(.7)
    require(current_value(app,slot,"open") is True,"auto fold stays unfolded with cursor in body")
    # Pointer held on blank panel blocks fold while mock position leaves.
    q=choose_blank(app.state(),slot)
    app.move(slot,q);app.send(slot,WM_LBUTTONDOWN,MK_LBUTTON,pack_xy(*q))
    cursor_buttons(app,OUT,1);time.sleep(.8)
    require(current_value(app,slot,"open") is True,"held panel drag/button protects auto fold")
    app.send(slot,WM_LBUTTONUP,0,pack_xy(*q))
    cursor_buttons(app,exclusive_body_point(app,slot))
    time.sleep(.3)
    cursor_buttons(app,OUT);app.leave(slot)
    # Delayed auto fold, not instant dismissal.
    time.sleep(.12)
    require(current_value(app,slot,"open") is True,"auto fold waits outside for delay")
    state_wait(app,slot,"open",False,"optional auto fold closes after outside delay")
    require(panel(app.state(),slot).get("manualOpen") is True,
            "automatic fold does not overwrite manual open preference")
    require(body_alpha(app,slot)==0,"auto-folded panel body stays absent")
    real_tab_alpha_wait(app,slot,0,"collapsed zero arrow idle")
    # Don't pop under an unrelated button held elsewhere. Release then allow
    # same tab geometry to wake and unfold without pointer dispatch.
    tp=cursor_target(app,slot,"tabRect")
    cursor_buttons(app,tp,1);time.sleep(.7)
    require(current_value(app,slot,"open") is False,"external held drag does not unfold zero tab")
    cursor_buttons(app,tp,0)
    state_wait(app,slot,"open",True,"zero arrow automatically unfolds on cursor hover")
    cursor_buttons(app,exclusive_body_point(app,slot))
    alpha_wait(app,slot,255,"auto-unfolded zero body becomes visible")
    # Manual collapsed latch, if user clicks current tab on an auto panel.
    # Within the offscreen position fixture the collapsed vertical tab is
    # 44x58 at HWND origin. Use the intersection with expanded left tab so
    # the mock pointer literally stays over both before and after click.
    r=rect(panel(app.state(),slot)["tabRect"])
    x0,y0=max(0,r[0]),max(0,r[1])
    x1,y1=min(44,r[0]+r[2]),min(58,r[1]+r[3])
    if x1>x0 and y1>y0:
        same=((x0+x1)//2,(y0+y1)//2)
    else:same=center(r)
    cursor_buttons(app,screen_point(app.hwnd(slot),same))
    app.click(slot,same)
    state_wait(app,slot,"open",False,"manual tab click collapses optional auto panel")
    require(panel(app.state(),slot).get("manualOpen") is False,
            "manual collapse updates explicit saved manual state")
    tp=cursor_target(app,slot,"tabRect")
    cursor_buttons(app,tp);time.sleep(.7)
    require(current_value(app,slot,"open") is False,"manual collapse stays latched while cursor on same tab")
    cursor_buttons(app,OUT);time.sleep(.35)
    cursor_buttons(app,tp)
    state_wait(app,slot,"open",True,"auto unfold reactivates after cursor first leaves tab")
    cursor_buttons(app,exclusive_body_point(app,slot))
    require(current_value(app,1,"autoFold") is False and current_value(app,1,"open") is True,
            "auto fold preference/action remains per monitor")
    no_io(app,initial_levels,n,c,"new opacity and auto fold")


def startup_state(app,want,label):
    st=after(app,lambda z:z.get("startAtLogin") is want,label)
    require(st["startAtLogin"] is want,label)

def check_login(app):
    slot=1
    baseline=app.state(); n=len(app.actions()); c=cue_count(baseline)
    require(baseline.get("startAtLogin") is False,"mock startup login initially off")
    path=app.profile/"mock-login.json"
    require(not path.exists(),"mock login file absent at startup (no implicit write)")
    def audit(want):
        require(wait(lambda:path.exists() and json.loads(path.read_text(encoding="utf-8"))=={"enabled":want},
                     "isolated mock login state"),"isolated mock-login.json exact explicit toggle "+str(want))
    click_with_cursor(app,slot,"Settings");wait_mode(app,slot,"settings")
    click_with_cursor(app,slot,"StartAtLogin")
    startup_state(app,True,"actual Settings Start at login toggles mock true")
    audit(True)
    click_with_cursor(app,slot,"StartAtLogin")
    startup_state(app,False,"actual Settings Start at login toggles mock false")
    audit(False)
    click_with_cursor(app,slot,"StartAtLogin")
    startup_state(app,True,"mock startup login enabled for restart")
    audit(True)
    click_with_cursor(app,slot,"Back");wait_mode(app,slot,"mixer")
    no_io(app,baseline,n,c,"startup login controls")

def check_013(app,initial):
    require(initial.get("mock") is True,"test-only mock host, no real device mode")
    require(not app.actions() and not app.errors(),"startup no native hardware writes")
    getclass=api(U,"GetClassLongPtrW",C.c_size_t,W.HWND,C.c_int)
    require(bool(getclass(app.hwnd(1),-14)) and bool(getclass(app.hwnd(3),-14)),
            "actual native panel class loads real application icon")
    require(initial.get("trayIconLoaded") is True,
            "actual native tray NOTIFYICONDATAW loaded embedded app icon (not registered in mock)")
    check_drag_control(app,initial)
    check_opacity_and_auto(app)
    check_login(app)
    require(current_value(app,3,"edge")=="left","user-edited dock still selected")
    require(layout_snapshot(app.state(),3)==layout_snapshot(initial,3),"all new features preserve prior tile layout")
    require(layout_snapshot(app.state(),1)==layout_snapshot(initial,1),"legacy second layout preserved untouched")

def check_restart_013(app,initial):
    require(initial["startAtLogin"] is True,"isolated mock startup toggle persisted across restart")
    path=app.profile/"mock-login.json"
    require(json.loads(path.read_text(encoding="utf-8"))=={"enabled":True},
            "isolated mock login readback after restart exact")
    require(current_value(app,3,"edge")=="left","restart retains last user-selected edge")
    require(current_value(app,3,"opacity")==0 and current_value(app,3,"arrowOpacity")==0,
            "restart restores both zero opacity choices")
    require(current_value(app,3,"autoFold") is True,"restart restores enabled auto fold")
    require(current_value(app,1,"opacity")==50 and current_value(app,1,"arrowOpacity")==70
            and current_value(app,1,"autoFold") is False,
            "restart restores other independent default monitor settings")
    require(not app.actions() and not app.errors(),"restart no device changes")
    require(volume(initial,"Music")==56,"restart does not replay previous audio test setting")
    # Restart may restore the manually saved expanded state or an auto-fold
    # current state. Either must be recoverable using exact physical tab.
    if current_value(app,3,"open") is False:
        cursor_buttons(app,cursor_target(app,3,"tabRect"))
        state_wait(app,3,"open",True,"restored zero arrow auto unfolds")
    cursor_buttons(app,exclusive_body_point(app,3))
    alpha_wait(app,3,255,"restored zero body wakes via geometry")
    # Startup checkbox is actual global control, turn it off again in the
    # isolated test state; never change the real Run registry.
    click_with_cursor(app,1,"Settings");wait_mode(app,1,"settings")
    click_with_cursor(app,1,"StartAtLogin")
    startup_state(app,False,"restored startup setting can be disabled after restart")
    require(json.loads(path.read_text(encoding="utf-8"))=={"enabled":False},
            "explicit disable writes only isolated mock startup state")
    no_io(app,initial,0,cue_count(initial),"restart and startup disable")

if __name__=="__main__":
    ap=argparse.ArgumentParser()
    ap.add_argument("--exe",type=Path,default=ROOT/"target"/"release"/"floating-goxlr-panel.exe")
    run(ap.parse_args().exe.resolve())

