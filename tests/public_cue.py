"""Actual public-edition native mock entrypoint cue tests.

Generates a tiny artificial impulse only in each test temporary profile.
No personal or bundled sound; no real playback, endpoint or hardware I/O.
"""
from __future__ import annotations
import argparse
import hashlib
from pathlib import Path
import tempfile
import time

from pure_native_ui import (
    ROOT, Native, synthetic_wav, require, CHECKS, after, wait, action_click,
    wait_mode, mode, tile_rect, center, volume, cue_count, audio_map,
    brightness_map, set_dpi_context, private, pid_of, GetForegroundWindow,
)

SLOT=1
def state_available(app,enabled,available,label):
    st=after(app,lambda s:s["volumeFeedbackEnabled"] is enabled and s["cueAvailable"] is available,
             label)
    require(st["volumeFeedbackEnabled"] is enabled and st["cueAvailable"] is available,label)
    return st

def toggle(app,enabled,available,label):
    if mode(app.state(),SLOT)!="settings":
        action_click(app,SLOT,"Settings");wait_mode(app,SLOT,"settings")
    before=cue_count(app.state())
    action_click(app,SLOT,"Sound")
    state_available(app,enabled,available,label)
    require(cue_count(app.state())==before,"sound toggle never replays a pending old cue")
    action_click(app,SLOT,"Back");wait_mode(app,SLOT,"mixer")

def wheel(app,delta,expected,description):
    before=app.state(); n=len(app.actions()); cues=cue_count(before)
    old=volume(before,"Music")
    q=center(tile_rect(before,SLOT,"Music"))
    app.wheel(SLOT,q,delta)
    # Ordinary Win32 wheel delta is divided by 25; host clamps extreme
    # request to [-100,+100] before sending to mock audio worker.
    change=max(-100,min(100,delta/25))
    target=max(0,min(100,old+change))
    st=after(app,lambda z:abs(volume(z,"Music")-target)<.05,"mock confirmed volume adjustment")
    rows=wait(lambda:app.actions() if len(app.actions())>n else None,"explicit mock action")
    require(len(rows)==n+1 and rows[-1]["type"]=="audio_adjust" and rows[-1]["source"]=="Music",
            description+" still routes exact mock audio action")
    if expected:
        after(app,lambda z:cue_count(z)==cues+1,description+" expected one mock cue")
        require(cue_count(app.state())==cues+1,description+" exactly one validated mock cue")
    else:
        time.sleep(.18)
        require(cue_count(app.state())==cues,description+" no mock cue")
    require(brightness_map(app.state())==brightness_map(before),"cue tests never alter mock brightness")
    require(pid_of(GetForegroundWindow())!=app.pid,"cue tests never activate native mock panel")
    return st

def check_initial(app,profile):
    start=app.attach((1,))
    require(start.get("mock") is True,"actual isolated public mock mode")
    require(not app.actions() and cue_count(start)==0,"fresh public startup no action or cue")
    require(start["volumeFeedbackEnabled"] is False and start["cueAvailable"] is False,
            "public fresh default OFF suppresses even valid local file")
    require(private(profile)["volumeFeedbackEnabled"] is False,"public default OFF persisted in fresh profile")
    wheel(app,120,False,"valid local file while public OFF")
    toggle(app,True,True,"explicit ON with valid stereo PCM16 48k WAV")
    wheel(app,120,True,"valid explicitly enabled file")
    # Explicit confirmed zero and unchanged levels do not play a tick even
    # while file remains valid and setting enabled.
    wheel(app,-3000,False,"clamped zero")
    wheel(app,-120,False,"already zero")
    wheel(app,120,True,"return from zero to positive level")
    toggle(app,False,False,"explicit OFF with valid file")
    wheel(app,120,False,"valid file while OFF")
    toggle(app,True,True,"explicit re-enable validates current local file")
    # Missing or malformed file must immediately fail closed, without a
    # restart and without retaining old valid PCM or incrementing mock count.
    wav=profile/"volume-feedback.wav"; wav.unlink()
    wheel(app,120,False,"missing local WAV while explicitly enabled")
    state_available(app,True,False,"missing cue updates actual availability false")
    wav.write_bytes(b"not a RIFF WAV")
    wheel(app,120,False,"malformed local WAV while enabled")
    state_available(app,True,False,"malformed cue remains unavailable")
    synthetic_wav(profile,rate=44100,channels=1)
    wheel(app,120,False,"wrong format WAV while enabled")
    state_available(app,True,False,"wrong rate/channels fail validation")
    synthetic_wav(profile,frames=12001)
    wheel(app,120,False,"oversize duration WAV while enabled")
    state_available(app,True,False,"duration above 250 ms fails validation")
    synthetic_wav(profile)
    wheel(app,120,True,"valid replacement recovered without restart")
    state_available(app,True,True,"valid replacement updates availability")
    wav.unlink()
    require(not app.errors(),"cue validation failures do not fail legitimate mock volume actions")
    require(private(profile)["volumeFeedbackEnabled"] is True,"explicit enabled preference persisted for restart")

def check_restart(app,profile):
    st=app.attach((1,))
    require(st.get("mock") is True and st["volumeFeedbackEnabled"] is True,
            "restart restores explicitly enabled preference")
    require(st["cueAvailable"] is False and not (profile/"volume-feedback.wav").exists(),
            "restart has no injected fallback sound when local file missing")
    require(cue_count(st)==0 and not app.actions(),"restart never replays cue or hardware state")
    wheel(app,120,False,"enabled restart with still missing local file")
    synthetic_wav(profile)
    wheel(app,120,True,"valid explicit local file supplied after restart")
    toggle(app,False,False,"restart explicit OFF")
    require(not app.errors(),"public cue restart no mock endpoint errors")

def run(exe):
    set_dpi_context()
    print("PUBLIC CANDIDATE",hashlib.sha256(exe.read_bytes()).hexdigest(),flush=True)
    with tempfile.TemporaryDirectory(prefix="goxlr-public-cue-",ignore_cleanup_errors=True) as d:
        profile=Path(d)
        # There is no settings file: prove a fresh profile remains OFF even
        # with a valid, synthetic local sound file already provided.
        synthetic_wav(profile)
        app=Native(exe,profile)
        try:check_initial(app,profile)
        finally:app.close()
        for name in ("mock-state.json","mock-actions.jsonl","mock-errors.jsonl","mock-command.json"):
            p=profile/name
            if p.exists():p.unlink()
        app=Native(exe,profile)
        try:check_restart(app,profile)
        finally:app.close()
    print(f"PASSED {len(CHECKS)}/{len(CHECKS)} focused public local WAV cue checks",flush=True)

if __name__=="__main__":
    ap=argparse.ArgumentParser()
    ap.add_argument("--exe",type=Path,default=ROOT/"target"/"release"/"floating-goxlr-panel.exe")
    run(ap.parse_args().exe.resolve())

