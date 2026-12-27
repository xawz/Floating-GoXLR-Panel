//! Optional native feedback from a WAV provided locally by the user.
//! No bundled recording, oscillator, pitch bend or system-volume write.
//! Audio is opened lazily after a deliberate confirmed adjustment.
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::windows::{fs::{MetadataExt, OpenOptionsExt}, io::AsRawHandle};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use windows::core::PSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{GetFinalPathNameByHandleW, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, VOLUME_NAME_DOS};
use windows::Win32::Media::Audio::{
    waveOutClose, waveOutOpen, waveOutPrepareHeader, waveOutReset, waveOutUnprepareHeader,
    waveOutWrite, CALLBACK_NULL, HWAVEOUT, WAVEFORMATEX, WAVEHDR, WAVE_FORMAT_PCM, WAVE_MAPPER,
};

const RATE: u32 = 48_000;
const CHANNELS: u16 = 2;
const BITS: u16 = 16;
const FRAME_BYTES: usize = 4;
const MAX_FRAMES: usize = 12_000; // 250 ms at 48 kHz
const MAX_DATA: usize = MAX_FRAMES * FRAME_BYTES;
const MAX_FILE: usize = MAX_DATA + 4096; // bound RIFF headers/metadata too
const REPARSE: u32 = 0x400;
const SAMPLE_NAME: &str = "volume-feedback.wav";

fn u16_at(b: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(offset..offset.checked_add(2)?)?.try_into().ok()?))
}
fn u32_at(b: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(offset..offset.checked_add(4)?)?.try_into().ok()?))
}
/// Strict little-endian PCM container: 48 kHz stereo, signed 16-bit.
/// Unknown ancillary chunks are ignored only inside the bounded RIFF.
fn parse_wav(bytes: &[u8]) -> Option<Vec<i16>> {
    if bytes.len() < 44 || bytes.len() > MAX_FILE || bytes.get(..4)? != b"RIFF" ||
        bytes.get(8..12)? != b"WAVE" || (u32_at(bytes,4)? as usize).checked_add(8)? != bytes.len() { return None; }
    let mut pos=12usize;
    let mut fmt=false;
    let mut data=None;
    while pos < bytes.len() {
        let tag=bytes.get(pos..pos.checked_add(4)?)?;
        let len=u32_at(bytes,pos.checked_add(4)?)? as usize;
        let begin=pos.checked_add(8)?;
        let end=begin.checked_add(len)?;
        let chunk=bytes.get(begin..end)?;
        pos=end.checked_add(len & 1)?;
        if pos>bytes.len() {return None;}
        if tag==b"fmt " {
            if fmt || data.is_some() || len!=16 || u16_at(chunk,0)?!=1 ||
                u16_at(chunk,2)?!=CHANNELS || u32_at(chunk,4)?!=RATE ||
                u32_at(chunk,8)?!=RATE*FRAME_BYTES as u32 ||
                u16_at(chunk,12)?!=FRAME_BYTES as u16 || u16_at(chunk,14)?!=BITS { return None; }
            fmt=true;
        } else if tag==b"data" {
            if !fmt || data.is_some() || len==0 || len>MAX_DATA || len%FRAME_BYTES!=0 { return None; }
            data=Some(chunk);
        }
    }
    Some(data?.chunks_exact(2).map(|p|i16::from_le_bytes([p[0],p[1]])).collect())
}

fn local_sample_path(path: &Path) -> bool {
    let mut parts=path.components();
    matches!(parts.next(),Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_)|Prefix::VerbatimDisk(_))) &&
        matches!(parts.next(),Some(Component::RootDir)) &&
        parts.all(|part|matches!(part,Component::Normal(s) if s.to_str().is_some_and(|s|!s.contains(':')))) &&
        path.file_name().and_then(|s|s.to_str())==Some(SAMPLE_NAME)
}
fn regular_sample(meta: &fs::Metadata) -> bool {
    meta.is_file() && meta.file_attributes()&REPARSE==0 && (44..=MAX_FILE as u64).contains(&meta.len())
}
fn ordinary_parents(path: &Path) -> bool {
    path.ancestors().skip(1).all(|p|fs::symlink_metadata(p).is_ok_and(|m|m.is_dir()&&m.file_attributes()&REPARSE==0))
}
fn same_final_path(path: &Path,file: &File) -> bool {
    // The opened handle must resolve to the exact requested local path, even
    // if an ancestor was exchanged for a junction during the open.
    let mut buf=vec![0u16;32768];
    let count=unsafe{GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()),&mut buf,VOLUME_NAME_DOS)} as usize;
    if count==0 || count>=buf.len(){return false;}
    let Ok(actual)=String::from_utf16(&buf[..count]) else {return false;};
    let Some(wanted)=path.to_str() else {return false;};
    let actual=actual.strip_prefix(r"\\?\").unwrap_or(&actual);
    let wanted=wanted.strip_prefix(r"\\?\").unwrap_or(wanted);
    // Case-insensitive ASCII is conservative for non-ASCII aliases: an
    // unrecognized spelling stays unavailable rather than reading elsewhere.
    actual.eq_ignore_ascii_case(wanted)
}
fn read_sample(path:&Path)->Option<Vec<i16>> {
    if !local_sample_path(path) || !ordinary_parents(path) || !regular_sample(&fs::symlink_metadata(path).ok()?) {return None;}
    // Open the reparse point itself, not its target. Prevent concurrent
    // modification/rename while the bounded sample is being read.
    let file=OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(path).ok()?;
    let meta=file.metadata().ok()?;
    if !regular_sample(&meta) || !same_final_path(path,&file) || !ordinary_parents(path) {return None;}
    let mut bytes=Vec::with_capacity(meta.len() as usize);
    file.take((MAX_FILE+1) as u64).read_to_end(&mut bytes).ok()?;
    if bytes.len()!=meta.len() as usize {return None;}
    parse_wav(&bytes)
}

/// Positive gain only if a deliberate effective level changed; zero means
/// cancel any active tick without starting a silent source.
fn cue_gain(before: f64, after: f64) -> Option<f64> {
    if !before.is_finite() || !after.is_finite() { return None; }
    let old = before.clamp(0.0, 100.0);
    let new = after.clamp(0.0, 100.0);
    if old == new { return None; }
    Some(new / 100.0)
}
fn scaled_pcm(pcm: &[i16], gain: f64) -> Vec<i16> {
    let gain = if gain.is_finite() { gain.clamp(0.0, 1.0) } else { 0.0 };
    pcm.iter().map(|&sample| {
        // Multiply only amplitude; no resampling or playback-rate variation.
        (f64::from(sample) * gain).round().clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
    }).collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Command { Play(f64), Stop }
struct State {
    enabled: bool,
    revision: u64,
    pending: Option<Command>,
    closed: bool,
}
type Shared = Arc<(Mutex<State>, Condvar)>;

trait CueSink {
    /// Called on worker only. Permit is checked again immediately before
    /// native audio submission in case a newer gesture or Off superseded it.
    fn play(&mut self, gain: f64, permit: &dyn Fn() -> bool);
    fn stop(&mut self);
    fn disable(&mut self) { self.stop(); }
}

pub struct Feedback {
    shared: Shared,
    worker: Option<JoinHandle<()>>,
    sample_path: Option<PathBuf>,
}
impl Feedback {
    pub fn new(enabled: bool, path:PathBuf) -> Self {
        let worker_path=path.clone();
        let mut result=Self::spawn(enabled, move||WaveSink{path:worker_path,voice:None,failure_logged:false});
        result.sample_path=Some(path);
        result
    }
    /// Explicit read-only status check. Off does not read/decode/open audio.
    /// Never returns true for an absent, malformed or linked sample.
    pub fn available(&self)->bool {
        let enabled=self.shared.0.lock().is_ok_and(|s|s.enabled&&!s.closed);
        enabled && self.sample_path.as_ref().is_some_and(|p|read_sample(p).is_some())
    }
    fn spawn<S: CueSink + 'static>(enabled: bool, make: impl FnOnce() -> S + Send + 'static) -> Self {
        let shared = Arc::new((Mutex::new(State { enabled, revision: 0, pending: None, closed: false }), Condvar::new()));
        let other = shared.clone();
        let worker = std::thread::Builder::new().name("volume-feedback".into()).spawn(move || {
            worker_loop(other, make());
        }).ok();
        Self { shared, worker, sample_path:None }
    }
    pub fn set_enabled(&self, enabled: bool) {
        let (lock, cv) = &*self.shared;
        let Ok(mut state) = lock.lock() else { return };
        if state.closed || state.enabled == enabled { return; }
        state.enabled = enabled;
        // Cancel active and pending on either transition. Turning on again
        // never replays a stale cue and does not open an audio device.
        state.revision = state.revision.wrapping_add(1);
        state.pending = Some(Command::Stop);
        cv.notify_one();
    }
    pub fn play(&self, before: f64, after: f64) {
        let Some(gain) = cue_gain(before, after) else { return };
        let (lock, cv) = &*self.shared;
        let Ok(mut state) = lock.lock() else { return };
        if state.closed || !state.enabled { return; }
        state.revision = state.revision.wrapping_add(1);
        // At most one pending cue. Rapid input replaces an old request
        // rather than queuing many stale sounds.
        state.pending = Some(if gain == 0.0 { Command::Stop } else { Command::Play(gain) });
        cv.notify_one();
    }
    pub fn stop(&self) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut state) = lock.lock() {
            if !state.closed {
                state.revision = state.revision.wrapping_add(1);
                state.pending = Some(Command::Stop);
                cv.notify_one();
            }
        }
    }
}
impl Drop for Feedback {
    fn drop(&mut self) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut state) = lock.lock() {
            state.closed = true;
            state.pending = None;
            state.revision = state.revision.wrapping_add(1);
            cv.notify_one();
        }
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
    }
}

fn worker_loop(shared: Shared, mut sink: impl CueSink) {
    let (lock, cv) = &*shared;
    loop {
        let (revision, command) = {
            let Ok(state) = lock.lock() else { break };
            let Ok(mut state) = cv.wait_while(state, |s| !s.closed && s.pending.is_none()) else { break };
            if state.closed {
                drop(state);
                sink.disable();
                break;
            }
            let Some(command) = state.pending.take() else { continue };
            (state.revision, command)
        };
        // One voice at a time. Stop the previous tick on a new real cue or
        // on zero/off. The lock is never held across native audio I/O.
        if command == Command::Stop && lock.lock().is_ok_and(|state| !state.enabled) {
            sink.disable();
        } else {
            sink.stop();
        }
        if let Command::Play(gain) = command {
            let permit = || lock.lock().is_ok_and(|state| {
                !state.closed && state.enabled && state.revision == revision
            });
            if permit() { sink.play(gain, &permit); }
        }
    }
}

/// Heap ownership is retained until waveOut returns the prepared buffer.
/// No driver-owned pointer may outlive its allocation.
struct Buffer {
    _samples: Vec<i16>,
    header: Box<WAVEHDR>,
}
struct Voice {
    handle: HWAVEOUT,
    current: Option<Buffer>,
}
impl Voice {
    fn open() -> Option<Self> {
        let mut handle = HWAVEOUT::default();
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: CHANNELS,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * u32::from(CHANNELS) * u32::from(BITS / 8),
            nBlockAlign: CHANNELS * (BITS / 8),
            wBitsPerSample: BITS,
            cbSize: 0,
        };
        let result = unsafe { waveOutOpen(Some(&mut handle), WAVE_MAPPER, &format, None, None, CALLBACK_NULL) };
        if result != 0 || handle.is_invalid() { None }
        else { Some(Self { handle, current: None }) }
    }
    fn stop(&mut self) -> bool {
        let Some(buffer) = self.current.as_mut() else { return true };
        // Reset returns queued buffers before unprepare; if a driver fails,
        // retain the buffer rather than handing it a dangling pointer.
        if unsafe { waveOutReset(self.handle) } != 0 { return false; }
        let size = std::mem::size_of::<WAVEHDR>() as u32;
        if unsafe { waveOutUnprepareHeader(self.handle, &mut *buffer.header, size) } != 0 { return false; }
        self.current = None;
        true
    }
    fn write(&mut self, pcm:&[i16], gain: f64, permit: &dyn Fn() -> bool) -> bool {
        if !self.stop() { return false; }
        if !permit() { return true; }
        if pcm.is_empty() || pcm.len()>MAX_FRAMES*usize::from(CHANNELS) || pcm.len()%usize::from(CHANNELS)!=0 {return false;}
        let mut samples = scaled_pcm(pcm,gain);
        let mut header = Box::new(WAVEHDR {
            lpData: PSTR(samples.as_mut_ptr().cast()),
            dwBufferLength: (samples.len() * std::mem::size_of::<i16>()) as u32,
            ..Default::default()
        });
        let size = std::mem::size_of::<WAVEHDR>() as u32;
        if unsafe { waveOutPrepareHeader(self.handle, &mut *header, size) } != 0 { return false; }
        let mut buffer = Buffer { _samples: samples, header };
        // Opening the default endpoint or preparing a buffer can take time.
        // An Off/newer gesture can invalidate this request in the meantime.
        if !permit() {
            if unsafe { waveOutUnprepareHeader(self.handle, &mut *buffer.header, size) } != 0 {
                self.current = Some(buffer);
                return false;
            }
            return true;
        }
        if unsafe { waveOutWrite(self.handle, &mut *buffer.header, size) } != 0 {
            if unsafe { waveOutUnprepareHeader(self.handle, &mut *buffer.header, size) } != 0 {
                self.current = Some(buffer);
            }
            return false;
        }
        self.current = Some(buffer);
        true
    }
}
impl Drop for Voice {
    fn drop(&mut self) {
        if self.stop() {
            let _ = unsafe { waveOutClose(self.handle) };
        } else if let Some(buffer) = self.current.take() {
            // Defensive rare driver failure: leak the tiny buffer/handle
            // instead of freeing memory still held by WinMM.
            std::mem::forget(buffer);
        }
    }
}
struct WaveSink { path:PathBuf, voice: Option<Voice>, failure_logged: bool }
impl CueSink for WaveSink {
    fn disable(&mut self) { self.voice.take(); }
    fn play(&mut self, gain: f64, permit: &dyn Fn() -> bool) {
        if !permit() { return; }
        let Some(pcm)=read_sample(&self.path) else {
            if !self.failure_logged {
                eprintln!("Volume feedback requires a valid local 48 kHz stereo PCM16 WAV (up to 250 ms).");
                self.failure_logged=true;
            }
            // No stale sample or voice retained if the optional WAV was removed.
            self.voice.take();
            return;
        };
        if !permit() {return;}
        if self.voice.is_none() { self.voice = Voice::open(); }
        // Do not open or submit while the checkbox is off. A lazily opened
        // device can be immediately closed on the pending Stop if canceled.
        let okay = self.voice.as_mut().is_some_and(|voice| voice.write(&pcm,gain, permit));
        if !okay {
            if !self.failure_logged {
                eprintln!("Volume feedback unavailable; mixer controls remain usable.");
                self.failure_logged = true;
            }
            // Retry opening only on a future deliberate gesture.
            self.voice.take();
        } else {
            self.failure_logged = false;
        }
    }
    fn stop(&mut self) {
        if let Some(voice) = self.voice.as_mut() {
            if !voice.stop() {
                if !self.failure_logged {
                    eprintln!("Volume feedback could not stop; closing its audio handle.");
                    self.failure_logged = true;
                }
                self.voice.take();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    #[derive(Clone, Debug, PartialEq)]
    enum Played { Play(f64), Stop }
    struct Fake { log: Arc<Mutex<Vec<Played>>> }
    impl CueSink for Fake {
        fn play(&mut self, gain: f64, permit: &dyn Fn() -> bool) {
            if permit() { self.log.lock().unwrap().push(Played::Play(gain)); }
        }
        fn stop(&mut self) { self.log.lock().unwrap().push(Played::Stop); }
    }
    fn fake(enabled: bool) -> (Feedback, Arc<Mutex<Vec<Played>>>) {
        let log = Arc::new(Mutex::new(Vec::new()));
        let captured = log.clone();
        (Feedback::spawn(enabled, move || Fake { log: captured }), log)
    }
    fn wait_for(log: &Arc<Mutex<Vec<Played>>>, predicate: impl Fn(&[Played]) -> bool) {
        let end=Instant::now()+Duration::from_secs(2);
        while !predicate(&log.lock().unwrap()) {
            assert!(Instant::now()<end,"mock feedback worker timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    #[test]
    fn local_pcm_fixture_and_linear_gain() {
        let pcm=[0,0,1001,-1001,32767,-32768,0,0];
        let bytes=wav_fixture(&pcm);
        assert_eq!(parse_wav(&bytes).as_deref(),Some(pcm.as_slice()));
        let full=scaled_pcm(&pcm,1.0);
        let half=scaled_pcm(&pcm,0.5);
        assert_eq!(full,pcm);
        assert_eq!(full[0..2],[0,0]);
        assert_eq!(full[full.len()-2..],[0,0]);
        assert!(full.iter().any(|s|*s!=0));
        for (a,b) in full.iter().zip(half.iter()) {
            assert!((f64::from(*b)-f64::from(*a)*0.5).abs()<=0.5);
        }
        assert_eq!(scaled_pcm(&pcm,2.0),full);
        assert!(scaled_pcm(&pcm,0.0).iter().all(|s|*s==0));
    }
    fn wav_fixture(pcm:&[i16])->Vec<u8> {
        let bytes=(pcm.len()*2) as u32;
        let mut out=Vec::new();
        out.extend(b"RIFF");out.extend((36+bytes).to_le_bytes());out.extend(b"WAVEfmt ");
        out.extend(16u32.to_le_bytes());out.extend(1u16.to_le_bytes());out.extend(CHANNELS.to_le_bytes());
        out.extend(RATE.to_le_bytes());out.extend((RATE*FRAME_BYTES as u32).to_le_bytes());
        out.extend((FRAME_BYTES as u16).to_le_bytes());out.extend(BITS.to_le_bytes());
        out.extend(b"data");out.extend(bytes.to_le_bytes());
        for s in pcm {out.extend(s.to_le_bytes());}
        out
    }
    #[test]
    fn strict_wave_format_and_size_limits() {
        for pcm in [vec![0,0],vec![0;MAX_FRAMES*2]] {assert_eq!(parse_wav(&wav_fixture(&pcm)),Some(pcm));}
        for pcm in [vec![],vec![0;3],vec![0;(MAX_FRAMES+1)*2]] {assert!(parse_wav(&wav_fixture(&pcm)).is_none());}
        let original=wav_fixture(&[1,-1,2,-2]);
        for (offset,value) in [(0,0),(4,0),(8,0),(12,0),(16,0),(20,3),(22,1),(24,0),(29,0),(32,2),(34,24),(36,0),(40,1)] {
            let mut invalid=original.clone();invalid[offset]=value;
            assert!(parse_wav(&invalid).is_none(),"invalid header at {offset}");
        }
        let mut truncated=original.clone();truncated.pop();assert!(parse_wav(&truncated).is_none());
        let mut duplicate=original.clone();duplicate.extend(&original[36..]);
        let size=(duplicate.len()-8) as u32;duplicate[4..8].copy_from_slice(&size.to_le_bytes());
        assert!(parse_wav(&duplicate).is_none());
        let mut unknown=original.clone();unknown.extend(b"JUNK");unknown.extend(1u32.to_le_bytes());unknown.extend([1,0]);
        let n=(unknown.len()-8) as u32;unknown[4..8].copy_from_slice(&n.to_le_bytes());
        assert_eq!(parse_wav(&unknown),Some(vec![1,-1,2,-2]));unknown.pop();
        let n=(unknown.len()-8) as u32;unknown[4..8].copy_from_slice(&n.to_le_bytes());assert!(parse_wav(&unknown).is_none());
    }
    #[test]
    fn optional_local_sample_appears_and_disappears_without_playback() {
        struct Temp(PathBuf);
        impl Drop for Temp {fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
        let root=Temp(std::env::temp_dir().join(format!("goxlr-public-cue-{}-{:x}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos())));
        fs::create_dir(&root.0).unwrap();
        let path=root.0.join(SAMPLE_NAME);
        let feedback=Feedback::new(false,path.clone());
        assert!(!feedback.available());
        fs::write(&path,wav_fixture(&[1,-1,2,-2])).unwrap();
        assert!(!feedback.available(),"Off must not inspect the sample");
        feedback.set_enabled(true);
        assert!(feedback.available());
        assert_eq!(read_sample(&path),Some(vec![1,-1,2,-2]));
        fs::write(&path,b"not a WAV").unwrap();assert!(!feedback.available());
        fs::remove_file(&path).unwrap();assert!(!feedback.available());
        fs::create_dir(&path).unwrap();assert!(!feedback.available());fs::remove_dir(&path).unwrap();
        assert!(!local_sample_path(&root.0.join("other.wav")));
        assert!(!local_sample_path(&root.0.join("nested").join("..").join(SAMPLE_NAME)));
        let other=root.0.join("fixture.wav");fs::write(&other,wav_fixture(&[1,-1])).unwrap();
        if std::os::windows::fs::symlink_file(&other,&path).is_ok(){
            assert!(!feedback.available());fs::remove_file(&path).unwrap();
        }
        drop(feedback);
    }
    #[test]
    fn gain_clamp_zero_noop_and_nan() {
        assert_eq!(cue_gain(30.0,50.0),Some(0.5));
        assert_eq!(cue_gain(30.0,130.0),Some(1.0));
        assert_eq!(cue_gain(30.0,0.0),Some(0.0));
        assert_eq!(cue_gain(30.0,-2.0),Some(0.0));
        assert_eq!(cue_gain(50.0,50.0),None);
        assert_eq!(cue_gain(100.0,110.0),None);
        assert_eq!(cue_gain(f64::NAN,20.0),None);
    }
    #[test]
    fn disabled_never_plays_and_reenable_is_lazy() {
        let (feedback,log)=fake(false);
        feedback.play(20.0,70.0);std::thread::sleep(Duration::from_millis(10));
        assert!(!log.lock().unwrap().iter().any(|p|matches!(p,Played::Play(_))));
        feedback.set_enabled(true);
        wait_for(&log,|v|v.contains(&Played::Stop));
        assert!(!log.lock().unwrap().iter().any(|p|matches!(p,Played::Play(_))));
        feedback.play(20.0,33.0);
        wait_for(&log,|v|v.contains(&Played::Play(0.33)));
        feedback.set_enabled(false);
        let prior=log.lock().unwrap().iter().filter(|p|matches!(p,Played::Play(_))).count();
        feedback.play(33.0,60.0);
        wait_for(&log,|v|v.last()==Some(&Played::Stop));
        assert_eq!(log.lock().unwrap().iter().filter(|p|matches!(p,Played::Play(_))).count(),prior);
    }
    #[test]
    fn zero_stops_active_and_unchanged_does_not_start() {
        let (feedback,log)=fake(true);
        feedback.play(10.0,30.0);
        wait_for(&log,|v|v.contains(&Played::Play(0.3)));
        let count=log.lock().unwrap().len();
        feedback.play(30.0,30.0);
        std::thread::sleep(Duration::from_millis(10));
        assert_eq!(log.lock().unwrap().len(),count);
        feedback.play(30.0,0.0);
        wait_for(&log,|v|v.last()==Some(&Played::Stop));
        assert_eq!(log.lock().unwrap().iter().filter(|p|matches!(p,Played::Play(_))).count(),1);
    }
    #[test]
    fn disabling_inflight_prevents_native_submission_and_closes_sink() {
        use std::sync::mpsc;
        struct WaitingFake {
            started: mpsc::Sender<()>, release: mpsc::Receiver<()>,
            log: Arc<Mutex<Vec<Played>>>, closed: Arc<std::sync::atomic::AtomicBool>,
        }
        impl CueSink for WaitingFake {
            fn play(&mut self,gain:f64, permit:&dyn Fn()->bool) {
                self.started.send(()).unwrap();
                self.release.recv_timeout(Duration::from_secs(2)).unwrap();
                if permit(){self.log.lock().unwrap().push(Played::Play(gain));}
            }
            fn stop(&mut self){self.log.lock().unwrap().push(Played::Stop);}
            fn disable(&mut self){
                self.closed.store(true,std::sync::atomic::Ordering::SeqCst);
                self.stop();
            }
        }
        let (start_tx,start_rx)=mpsc::channel();
        let (release_tx,release_rx)=mpsc::channel();
        let log=Arc::new(Mutex::new(Vec::new()));let captured=log.clone();
        let closed=Arc::new(std::sync::atomic::AtomicBool::new(false));let closed_worker=closed.clone();
        let feedback=Feedback::spawn(true,move||WaitingFake{started:start_tx,release:release_rx,log:captured,closed:closed_worker});
        feedback.play(10.0,30.0);
        start_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        feedback.set_enabled(false);
        feedback.play(30.0,80.0);
        release_tx.send(()).unwrap();
        wait_for(&log,|v|v.iter().filter(|p|**p==Played::Stop).count()>=2);
        assert!(closed.load(std::sync::atomic::Ordering::SeqCst));
        assert!(!log.lock().unwrap().iter().any(|p|matches!(p,Played::Play(_))));
    }
    #[test]
    fn newer_cue_cancels_inflight_before_native_submit() {
        use std::sync::mpsc;
        struct SlowFake {
            started: mpsc::Sender<()>,
            release: mpsc::Receiver<()>,
            log: Arc<Mutex<Vec<Played>>>,
            first: bool,
        }
        impl CueSink for SlowFake {
            fn play(&mut self,gain:f64, permit:&dyn Fn()->bool) {
                if self.first {
                    self.first=false;
                    self.started.send(()).unwrap();
                    self.release.recv_timeout(Duration::from_secs(2)).unwrap();
                }
                if permit(){self.log.lock().unwrap().push(Played::Play(gain));}
            }
            fn stop(&mut self){self.log.lock().unwrap().push(Played::Stop);}
        }
        let (start_tx,start_rx)=mpsc::channel();
        let (release_tx,release_rx)=mpsc::channel();
        let log=Arc::new(Mutex::new(Vec::new()));let captured=log.clone();
        let feedback=Feedback::spawn(true,move||SlowFake{started:start_tx,release:release_rx,log:captured,first:true});
        feedback.play(10.0,30.0);
        start_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        feedback.play(30.0,50.0);
        feedback.play(50.0,80.0);
        release_tx.send(()).unwrap();
        wait_for(&log,|v|v.contains(&Played::Play(0.8)));
        let plays:Vec<_>=log.lock().unwrap().iter().filter(|p|matches!(p,Played::Play(_))).cloned().collect();
        assert_eq!(plays,vec![Played::Play(0.8)]);
    }
}

