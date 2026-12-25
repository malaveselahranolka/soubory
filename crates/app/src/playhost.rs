//! `fm --play`: the process that plays one video or sound. fm's side is player.rs: it starts the
//! process, lends it the file and says in lines what to do; what happens goes back as frames,
//! whenever it happens. A codec that crashes or hangs costs this process and nothing else.
//!
//! It never opens a path, and it looks at the file before Windows does: what is no known kind of
//! media is refused, whatever its name says, for a playlist would have Windows ask a server.
//!
//! Media Foundation is taken with LoadLibrary: linked, fm.exe would not start on Windows N, which
//! comes without it, and every start of fm would load it.
//!
//! This file uses nothing of fm but helper.rs: tests/player.rs includes both.
use crate::helper::{self, Borrowed, InUse};
use std::ffi::c_void;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::Security::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::*;
use windows::Win32::System::Power::*;
use windows::Win32::System::Threading::*;
use windows::core::*;

/// Length in seconds (f64), 0 when it has none; width and height (u32); 1 for a picture plus 2 for
/// a sound (u8).
pub const META: u8 = 1;
/// The surface with the picture, a handle of this process (u64).
pub const SURFACE: u8 = 2;
/// The first picture is on it.
pub const PICTURE: u8 = 3;
/// Where it plays, in seconds (f64), four times a second.
pub const TIME: u8 = 4;
/// 0 paused, 1 plays, 2 is at the end (u8).
pub const STATE: u8 = 5;
/// A `seek` is done; where it plays now (f64).
pub const SOUGHT: u8 = 6;
/// A [`Problem`] (u8) and the codec's name.
pub const PROBLEM: u8 = 7;
/// Nothing yet, but at work.
pub const ALIVE: u8 = 8;

#[derive(Clone, Copy, PartialEq, Debug)]
#[repr(u8)]
pub enum Problem {
    /// Windows without Media Foundation.
    NoPlayer,
    /// No kind of file that Windows plays.
    Unknown,
    Codec,
    /// Plays on without its picture, or without its sound.
    CodecPicture,
    CodecSound,
    Damaged,
    Protected,
    /// A video plays on without sound.
    NoDevice,
    /// The same: there is a device, but it cannot be used now.
    Silent,
    /// The file could not be read; in place of the codec Windows' number of the error.
    Unread,
}

impl Problem {
    pub fn of(n: u8) -> Option<Problem> {
        use Problem::*;
        [NoPlayer, Unknown, Codec, CodecPicture, CodecSound, Damaged, Protected, NoDevice, Silent, Unread].into_iter().find(|p| *p as u8 == n)
    }
}

const TICK: Duration = Duration::from_millis(250);
/// After an error of reading the engine may just stand still. fm waits longer for a word.
const STANDS: Duration = Duration::from_secs(3);

enum In {
    Line(String),
    /// Of the engine with this number, with its two numbers.
    Event(u32, u32, usize, u32),
}

pub fn serve() -> i32 {
    lower();
    let (tx, rx) = channel();
    let mut host = Host::new(tx.clone());
    std::thread::spawn(move || {
        helper::serve(|line| {
            let _ = tx.send(In::Line(line.to_string()));
            None
        });
        // Without running any DLL's exit code, see `main`.
        unsafe {
            let _ = TerminateProcess(GetCurrentProcess(), 0);
        }
    });
    // Everything about the engine happens here, one thing after the other.
    loop {
        match rx.recv_timeout(TICK) {
            Ok(In::Line(l)) => host.line(&l),
            Ok(In::Event(n, e, a, b)) if n == host.n => host.event(MF_MEDIA_ENGINE_EVENT(e as i32), a, HRESULT(b as i32)),
            Ok(In::Event(..)) => {}
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return 0,
        }
        host.tell_time();
        host.stands();
    }
}

/// A codec with a hole in it cannot change the user's files: nothing here ever writes one.
fn lower() {
    unsafe {
        let (mut token, mut sid, mut acl, mut sd) = (HANDLE::default(), [0u64; 9], [0u32; 32], SECURITY_DESCRIPTOR::default());
        let (low, mut n) = (PSID(sid.as_mut_ptr().cast()), size_of_val(&sid) as u32);
        let (list, d) = (acl.as_mut_ptr().cast::<ACL>(), PSECURITY_DESCRIPTOR((&raw mut sd).cast()));
        let mut both = || {
            CreateWellKnownSid(WinLowLabelSid, None, Some(low), &mut n)?;
            // The process itself first: Windows opens it to hand over the surface with the picture,
            // and gives none when only the token is low.
            InitializeAcl(list, size_of_val(&acl) as u32, ACL_REVISION)?;
            AddMandatoryAce(list, ACL_REVISION, ACE_FLAGS(0), 1, low)?; // SYSTEM_MANDATORY_LABEL_NO_WRITE_UP
            InitializeSecurityDescriptor(d, 1)?;
            SetSecurityDescriptorSacl(d, true, Some(list), false)?;
            SetKernelObjectSecurity(GetCurrentProcess(), LABEL_SECURITY_INFORMATION, d)?;
            OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_DEFAULT, &mut token)?;
            let l = TOKEN_MANDATORY_LABEL { Label: SID_AND_ATTRIBUTES { Sid: low, Attributes: 0x20 } }; // SE_GROUP_INTEGRITY
            SetTokenInformation(token, TokenIntegrityLevel, (&raw const l).cast(), size_of_val(&l) as u32 + n)
        };
        // Without it the file still plays, as in any other player.
        let _: Result<()> = both();
        let _ = CloseHandle(token);
    }
}

/// The kind of file by how it begins, as an ending that tells Media Foundation the reader to take.
/// None: not one to play. AIFF is none either: Windows has no reader for it.
pub fn container(b: &[u8]) -> Option<&'static str> {
    let at = |i: usize, what: &[u8]| b.get(i..i + what.len()) == Some(what);
    let packets = |from: usize, size: usize| (0..4).all(|k| at(from + k * size, &[0x47]));
    Some(match b {
        // Old cameras wrote QuickTime without „ftyp“.
        _ if [b"ftyp", b"moov", b"mdat", b"wide", b"free", b"skip", b"pnot"].iter().any(|w| at(4, *w)) => "mp4",
        _ if at(0, &[0x1A, 0x45, 0xDF, 0xA3]) => "mkv",
        _ if at(0, b"RIFF") && at(8, b"AVI ") => "avi",
        _ if (at(0, b"RIFF") || at(0, b"RF64")) && at(8, b"WAVE") => "wav",
        _ if at(0, b"OggS") => "ogg",
        _ if at(0, b"fLaC") => "flac",
        _ if at(0, b"ID3") => "mp3",
        _ if at(0, &[0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11]) => "asf",
        _ if at(0, &[0, 0, 1, 0xBA]) => "mpg",
        _ if packets(0, 188) => "ts",
        _ if packets(4, 192) => "m2ts",
        // The head of an MPEG frame. Its layer tells it from the mark that begins a text in UTF-16.
        &[0xFF, x, y, ..] if x & 0xF6 == 0xF0 && y >> 2 & 15 < 13 => "aac",
        &[0xFF, x, y, ..] if x & 0xE0 == 0xE0 && x >> 3 & 3 != 1 && matches!(x >> 1 & 3, 1 | 2) && y >> 4 != 15 && y >> 2 & 3 != 3 => "mp3",
        _ => return None,
    })
}

const PRORES: GUID = GUID::from_u128(0x00000000_767a_494d_b478_f29d25dc9037);

/// The name people know it by, for the codecs that Windows sells or leaves out.
fn codec(sub: &GUID) -> &'static str {
    // Most subtypes are four letters in front of one tail; ProRes has a tail of its own and the
    // letters the other way round.
    let letters = match (GUID { data1: 0, ..*sub }) {
        x if x == MFVideoFormat_Base => sub.data1.to_le_bytes(),
        PRORES => sub.data1.to_be_bytes(),
        _ => [0; 4],
    };
    match &letters {
        b"HEVC" | b"HEVS" | b"hvc1" | b"hev1" | b"H265" => "HEVC",
        b"AV01" | b"av01" => "AV1",
        b"VP90" | b"vp09" => "VP9",
        b"apcn" | b"apch" | b"apcs" | b"apco" | b"ap4h" | b"ap4x" => "ProRes",
        // In an AVI the number of a wave format.
        b"ac-3" | [0, 0x20, 0, 0] => "AC-3",
        b"ec-3" => "E-AC-3",
        b"dtsc" | b"dtsh" | b"dtsl" | b"dtse" | b"dtsx" | [1, 0x20, 0, 0] => "DTS",
        b"alac" => "ALAC",
        b"mpg2" | b"MPG2" => "MPEG-2",
        _ => match *sub {
            x if x == MFAudioFormat_Dolby_AC3 || x == MFAudioFormat_Dolby_AC3_SPDIF => "AC-3",
            x if x == MFAudioFormat_Dolby_DDPlus => "E-AC-3",
            x if [MFAudioFormat_DTS, MFAudioFormat_DTS_RAW, MFAudioFormat_DTS_HD, MFAudioFormat_DTS_LBR, MFAudioFormat_DTS_XLL, MFAudioFormat_DTS_UHD].contains(&x) => "DTS",
            x if x == MFAudioFormat_ALAC => "ALAC",
            x if x == MFVideoFormat_MPEG2 => "MPEG-2",
            _ => "",
        },
    }
}

/// The functions of Media Foundation that are used, once it has started.
#[derive(Clone, Copy)]
struct Mf {
    attributes: unsafe extern "system" fn(*mut Option<IMFAttributes>, u32) -> HRESULT,
    manager: unsafe extern "system" fn(*mut u32, *mut Option<IMFDXGIDeviceManager>) -> HRESULT,
    stream: unsafe extern "system" fn(*mut c_void, *mut Option<IMFByteStream>) -> HRESULT,
    reader: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut Option<IMFSourceReader>) -> HRESULT,
    resolver: unsafe extern "system" fn(*mut Option<IMFSourceResolver>) -> HRESULT,
    result: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *mut Option<IMFAsyncResult>) -> HRESULT,
}

/// What a function has put in the place given to it.
fn made<T>(f: impl FnOnce(*mut Option<T>) -> HRESULT) -> Result<T> {
    let mut t = None;
    f(&mut t).ok()?;
    t.ok_or(E_FAIL.into())
}

impl Mf {
    fn load() -> Option<Mf> {
        // Debug builds: `FM_FAKE_NO_MF`, a Windows without it.
        if cfg!(debug_assertions) && std::env::var_os("FM_FAKE_NO_MF").is_some() {
            return None;
        }
        unsafe {
            let platform = LoadLibraryExW(w!("mfplat.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let readers = LoadLibraryExW(w!("mfreadwrite.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let start: unsafe extern "system" fn(u32, u32) -> HRESULT = std::mem::transmute(GetProcAddress(platform, s!("MFStartup"))?);
            start(MF_VERSION, MFSTARTUP_FULL).ok().ok()?;
            Some(Mf {
                attributes: std::mem::transmute(GetProcAddress(platform, s!("MFCreateAttributes"))?),
                manager: std::mem::transmute(GetProcAddress(platform, s!("MFCreateDXGIDeviceManager"))?),
                stream: std::mem::transmute(GetProcAddress(platform, s!("MFCreateMFByteStreamOnStream"))?),
                reader: std::mem::transmute(GetProcAddress(readers, s!("MFCreateSourceReaderFromByteStream"))?),
                resolver: std::mem::transmute(GetProcAddress(platform, s!("MFCreateSourceResolver"))?),
                result: std::mem::transmute(GetProcAddress(platform, s!("MFCreateAsyncResult"))?),
            })
        }
    }

    /// A view of the lent file with a position of its own.
    fn bytes(&self, file: &Borrowed) -> Result<IMFByteStream> {
        made(|b| unsafe { (self.stream)(file.stream().as_raw(), b) })
    }
}

/// Made while fm still opens the file: it is the slowest part of the start.
fn device() -> Option<ID3D11Device> {
    let make = |kind, flags| unsafe {
        let mut d = None;
        D3D11CreateDevice(None, kind, HMODULE::default(), flags, None, D3D11_SDK_VERSION, Some(&mut d), None, None).ok()?;
        d
    };
    let d = make(D3D_DRIVER_TYPE_HARDWARE, D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT).or_else(|| make(D3D_DRIVER_TYPE_WARP, D3D11_CREATE_DEVICE_BGRA_SUPPORT))?;
    // The engine and the decoders draw with it from threads of their own.
    unsafe {
        let _ = d.cast::<ID3D11Multithread>().ok()?.SetMultithreadProtected(true);
    }
    Some(d)
}

/// Whether there is a device for sound. Its mixer shows this process under fm's name.
fn speakers() -> bool {
    // Debug builds: `FM_FAKE_NO_SOUND`, a computer without any.
    if cfg!(debug_assertions) && std::env::var_os("FM_FAKE_NO_SOUND").is_some() {
        return false;
    }
    unsafe {
        let Ok(all) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else { return true };
        match all.GetDefaultAudioEndpoint(eRender, eMultimedia) {
            Err(e) => e.code() != ERROR_NOT_FOUND.to_hresult(),
            Ok(d) => {
                let _ = d.Activate::<IAudioSessionManager>(CLSCTX_ALL, None).and_then(|m| m.GetAudioSessionControl(None, 0)).and_then(|s| s.SetDisplayName(w!("Soubory"), std::ptr::null()));
                true
            }
        }
    }
}

#[implement(IMFMediaEngineNotify)]
struct Notify(Sender<In>, u32);

impl IMFMediaEngineNotify_Impl for Notify_Impl {
    fn EventNotify(&self, event: u32, a: usize, b: u32) -> Result<()> {
        let _ = self.0.send(In::Event(self.1, event, a, b));
        Ok(())
    }
}

/// The kind of track that Windows has no decoder for, kept from the engine: it would refuse the
/// whole file because of it.
type Hide = Option<GUID>;

/// Gives the engine the file with that track switched off.
#[implement(IMFMediaEngineExtension)]
struct Opener(Mf, GUID);

impl IMFMediaEngineExtension_Impl for Opener_Impl {
    fn CanPlayType(&self, _: BOOL, _: &BSTR) -> Result<MF_MEDIA_ENGINE_CANPLAY> {
        Ok(MF_MEDIA_ENGINE_CANPLAY_NOT_SUPPORTED)
    }

    fn BeginCreateObject(&self, name: &BSTR, bytes: Ref<IMFByteStream>, _: MF_OBJECT_TYPE, _: OutRef<IUnknown>, done: Ref<IMFAsyncCallback>, state: Ref<IUnknown>) -> Result<()> {
        unsafe {
            let (mut kind, mut source) = (MF_OBJECT_INVALID, None);
            made(|r| (self.0.resolver)(r))?.CreateObjectFromByteStream(bytes.ok()?, &HSTRING::from(name.to_string()), MF_RESOLUTION_MEDIASOURCE.0 as u32, None, &mut kind, &mut source)?;
            let source: IUnknown = IMFMediaSource::from(Without(source.ok_or(E_FAIL)?.cast()?, self.1)).cast()?;
            let r = made(|r| (self.0.result)(source.as_raw(), done.ok().map_or(std::ptr::null_mut(), |d| d.as_raw()), state.as_ref().map_or(std::ptr::null_mut(), |s| s.as_raw()), r))?;
            done.ok()?.Invoke(&r)
        }
    }

    fn CancelObjectCreation(&self, _: Ref<IUnknown>) -> Result<()> {
        Ok(())
    }

    fn EndCreateObject(&self, r: Ref<IMFAsyncResult>) -> Result<IUnknown> {
        unsafe { r.ok()?.GetObject() }
    }
}

/// A source without its tracks of one kind; all else is the source itself.
#[implement(IMFMediaSource, IMFGetService)]
struct Without(IMFMediaSource, GUID);

impl IMFMediaSource_Impl for Without_Impl {
    fn CreatePresentationDescriptor(&self) -> Result<IMFPresentationDescriptor> {
        unsafe {
            let p = self.0.CreatePresentationDescriptor()?;
            for i in 0..p.GetStreamDescriptorCount()? {
                let (mut on, mut d) = (BOOL(0), None);
                p.GetStreamDescriptorByIndex(i, &mut on, &mut d)?;
                if d.ok_or(E_FAIL)?.GetMediaTypeHandler()?.GetMajorType()? == self.1 {
                    p.DeselectStream(i)?;
                }
            }
            Ok(p)
        }
    }
    fn GetCharacteristics(&self) -> Result<u32> {
        unsafe { self.0.GetCharacteristics() }
    }
    fn Start(&self, p: Ref<IMFPresentationDescriptor>, format: *const GUID, from: *const PROPVARIANT) -> Result<()> {
        unsafe { self.0.Start(p.ok()?, format, from) }
    }
    fn Stop(&self) -> Result<()> {
        unsafe { self.0.Stop() }
    }
    fn Pause(&self) -> Result<()> {
        unsafe { self.0.Pause() }
    }
    fn Shutdown(&self) -> Result<()> {
        unsafe { self.0.Shutdown() }
    }
}

impl IMFMediaEventGenerator_Impl for Without_Impl {
    fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> Result<IMFMediaEvent> {
        unsafe { self.0.GetEvent(flags) }
    }
    fn BeginGetEvent(&self, done: Ref<IMFAsyncCallback>, state: Ref<IUnknown>) -> Result<()> {
        unsafe { self.0.BeginGetEvent(done.ok()?, state.as_ref()) }
    }
    fn EndGetEvent(&self, r: Ref<IMFAsyncResult>) -> Result<IMFMediaEvent> {
        unsafe { self.0.EndGetEvent(r.ok()?) }
    }
    fn QueueEvent(&self, what: u32, kind: *const GUID, status: HRESULT, value: *const PROPVARIANT) -> Result<()> {
        unsafe { self.0.QueueEvent(what, kind, status, value) }
    }
}

impl IMFGetService_Impl for Without_Impl {
    fn GetService(&self, service: *const GUID, riid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        let s: IMFGetService = self.0.cast()?;
        unsafe { (s.vtable().GetService)(s.as_raw(), service, riid, out).ok() }
    }
}

/// A track of the file, as its container describes it.
struct Track {
    kind: GUID,
    codec: &'static str,
    protected: bool,
}

struct Host {
    tx: Sender<In>,
    device: Option<JoinHandle<Option<ID3D11Device>>>,
    manager: Option<IMFDXGIDeviceManager>,
    file: Borrowed,
    _in_use: Option<InUse>,
    /// The ending for the kind of file.
    kind: &'static str,
    mf: Option<Mf>,
    engine: Option<IMFMediaEngineEx>,
    /// Counts the engines made: what one says after its end is not of the next.
    n: u32,
    hide: Hide,
    /// What fm has asked for, for an engine made anew, and where that one goes on.
    volume: f64,
    muted: bool,
    play: bool,
    size: Option<(i32, i32)>,
    from: Option<f64>,
    /// Why there is no device for the sound, and whether the one for the picture was made anew.
    quiet: Option<Problem>,
    renewed: bool,
    /// Its picture has a surface.
    video: bool,
    playing: bool,
    /// The position is being dragged; whether it is to play then.
    dragged: Option<bool>,
    told: (Instant, f64),
    /// It knows what is in the file, and when it did something last.
    known: bool,
    moved: Instant,
}

impl Host {
    fn new(tx: Sender<In>) -> Host {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        Host {
            tx,
            device: Some(std::thread::spawn(device)),
            manager: None,
            file: Borrowed::default(),
            _in_use: None,
            kind: "",
            mf: None,
            engine: None,
            n: 0,
            hide: None,
            // Not a sound before fm has said how loud.
            volume: 0.0,
            muted: true,
            play: false,
            size: None,
            from: None,
            quiet: None,
            renewed: false,
            video: false,
            playing: false,
            dragged: None,
            told: (Instant::now(), -1.0),
            known: false,
            moved: Instant::now(),
        }
    }

    fn line(&mut self, line: &str) {
        let mut words = line.split(' ');
        let what = words.next().unwrap_or_default();
        let n: Vec<f64> = words.filter_map(|w| w.parse().ok()).collect();
        if let ("open", [handle, ..]) = (what, &n[..]) {
            say(ALIVE, &[]);
            // A handle is far below what an f64 holds exactly.
            if let Err(p) = self.open(*handle as usize) {
                self.refuse(p, "");
            }
            return;
        }
        #[cfg(debug_assertions)]
        match what {
            // Does not answer any more, or crashes: what a test asks for.
            "hang" => loop {
                std::thread::park();
            },
            "crash" => unsafe { (8 as *mut u64).write_volatile(0) },
            // The engine stops with this error, as when a device is gone.
            "fail" => {
                if let (Some(e), &[code]) = (&self.engine, &n[..]) {
                    let _ = unsafe { e.Shutdown() };
                    // It is asked for its time once more before the error is known.
                    std::thread::sleep(TICK);
                    let _ = self.tx.send(In::Event(self.n, MF_MEDIA_ENGINE_EVENT_ERROR.0 as u32, MF_MEDIA_ENGINE_ERR_DECODE.0 as usize, code as u32));
                }
            }
            // One of the switches above, for this process alone.
            "fake" => unsafe { std::env::set_var(line.trim_start_matches("fake "), "1") },
            _ => {}
        }
        let Some(e) = self.engine.clone() else { return };
        self.moved = Instant::now();
        // What cannot be done now shows by what is told, or by the silence.
        let _ = unsafe {
            match (what, &n[..]) {
                // While the position is dragged it stands still, and does this when it is let go.
                ("play" | "pause", _) if self.dragged.is_some() => {
                    self.play = what == "play";
                    self.dragged = Some(self.play);
                    say(STATE, &[self.play as u8]);
                    Ok(())
                }
                ("play", _) => {
                    self.play = true;
                    e.Play()
                }
                ("pause", _) => {
                    self.play = false;
                    // One that never played has no event for it.
                    if e.IsPaused().as_bool() {
                        say(STATE, &[0]);
                    }
                    e.Pause()
                }
                ("volume", &[v]) => {
                    self.volume = v.clamp(0.0, 1.0);
                    e.SetVolume(self.volume)
                }
                ("mute", &[on]) => {
                    self.muted = on != 0.0;
                    e.SetMuted(self.muted)
                }
                ("size", &[w, h]) => {
                    self.size = Some((w as i32, h as i32));
                    size(&e, w as i32, h as i32)
                }
                ("seek", &[to, exact]) => self.seek(&e, to, exact != 0.0),
                _ => Ok(()),
            }
        };
    }

    /// While it is dragged the nearest whole picture is enough, and there is silence.
    fn seek(&mut self, e: &IMFMediaEngineEx, to: f64, exact: bool) -> Result<()> {
        self.told.1 = to;
        unsafe {
            if !exact {
                if self.dragged.is_none() {
                    // Not whether it does so yet: that is told later.
                    self.dragged = Some(self.play);
                    e.Pause()?;
                }
                return e.SetCurrentTimeEx(to, MF_MEDIA_ENGINE_SEEK_MODE_APPROXIMATE);
            }
            e.SetCurrentTimeEx(to, MF_MEDIA_ENGINE_SEEK_MODE_NORMAL)?;
            if self.dragged.take() == Some(true) { e.Play() } else { Ok(()) }
        }
    }

    fn open(&mut self, handle: usize) -> std::result::Result<(), Problem> {
        self._in_use = Some(self.file.lend(handle).map_err(|_| Problem::Damaged)?);
        let mut head = [0; 1024];
        let n = self.file.read_at(0, &mut head).map_err(|_| Problem::Damaged)?;
        self.kind = container(&head[..n]).ok_or(Problem::Unknown)?;
        self.mf = Some(Mf::load().ok_or(Problem::NoPlayer)?);
        self.quiet = (!speakers()).then_some(Problem::NoDevice);
        self.start().map_err(|e| if e.code() == REGDB_E_CLASSNOTREG { Problem::NoPlayer } else { Problem::Damaged })
    }

    fn start(&mut self) -> Result<()> {
        unsafe {
            if let Some(e) = self.engine.take() {
                let _ = e.Shutdown();
            }
            let mf = self.mf.ok_or(E_FAIL)?;
            if !matches!(self.kind, "wav" | "mp3" | "aac" | "flac") && let Some(d) = self.device.take().and_then(|d| d.join().ok()?) {
                let mut token = 0;
                let m = made(|m| (mf.manager)(&mut token, m))?;
                m.ResetDevice(&d, token)?;
                self.manager = Some(m);
            }
            let a = made(|a| (mf.attributes)(a, 4))?;
            self.n += 1;
            a.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &IMFMediaEngineNotify::from(Notify(self.tx.clone(), self.n)))?;
            a.SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32)?;
            if let Some(m) = &self.manager {
                a.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, m)?;
            }
            if let Some(kind) = self.hide {
                a.SetUnknown(&MF_MEDIA_ENGINE_EXTENSION, &IMFMediaEngineExtension::from(Opener(mf, kind)))?;
            }
            let factory: IMFMediaEngineClassFactory = CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
            let e: IMFMediaEngineEx = factory.CreateInstance(if self.quiet.is_none() { 0 } else { MF_MEDIA_ENGINE_FORCEMUTE.0 as u32 }, &a)?.cast()?;
            if self.manager.is_some() {
                e.EnableWindowlessSwapchainMode(true)?;
            }
            e.SetMuted(self.muted)?;
            e.SetVolume(self.volume)?;
            e.SetPreload(MF_MEDIA_ENGINE_PRELOAD_AUTOMATIC)?;
            e.SetSourceFromByteStream(&mf.bytes(&self.file)?, &BSTR::from(format!("a.{}", self.kind)))?;
            if self.play && self.from.is_none() {
                e.Play()?;
            }
            self.engine = Some(e);
        }
        say(ALIVE, &[]);
        Ok(())
    }

    fn event(&mut self, event: MF_MEDIA_ENGINE_EVENT, a: usize, hr: HRESULT) {
        let Some(e) = self.engine.clone() else { return };
        match event {
            MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA => {
                self.known = true;
                self.meta(&e);
                self.missing(&e);
                if let Some(at) = self.from.take() {
                    let _ = unsafe { e.SetCurrentTimeEx(at, MF_MEDIA_ENGINE_SEEK_MODE_NORMAL) };
                    if self.play && self.dragged.is_none() {
                        let _ = unsafe { e.Play() };
                    }
                }
            }
            // Another size in the middle of a video.
            MF_MEDIA_ENGINE_EVENT_FORMATCHANGE if self.video => self.meta(&e),
            MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY => say(PICTURE, &[]),
            MF_MEDIA_ENGINE_EVENT_PLAYING => self.state(1),
            MF_MEDIA_ENGINE_EVENT_PAUSE => self.state(0),
            MF_MEDIA_ENGINE_EVENT_ENDED => {
                (self.play, self.told.1) = (false, -1.0);
                self.state(2);
            }
            MF_MEDIA_ENGINE_EVENT_SEEKED => {
                let t = unsafe { e.GetCurrentTime() };
                self.told.1 = t;
                say(SOUGHT, &t.to_le_bytes());
            }
            MF_MEDIA_ENGINE_EVENT_ERROR => self.failed(MF_MEDIA_ENGINE_ERR(a as i32), hr),
            // Some of these come while it stands still.
            _ => return,
        }
        self.moved = Instant::now();
    }

    fn state(&mut self, s: u8) {
        self.playing = s == 1;
        // The pause while the position is dragged is nobody's business.
        if self.dragged.is_none() {
            say(STATE, &[s]);
        }
        unsafe {
            SetThreadExecutionState(if self.playing && self.video { ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED } else { ES_CONTINUOUS });
        }
    }

    fn meta(&mut self, e: &IMFMediaEngineEx) {
        unsafe {
            let (video, sound) = (e.HasVideo().as_bool(), e.HasAudio().as_bool());
            let (mut w, mut h, mut x, mut y) = (0, 0, 0, 0);
            if video {
                let _ = e.GetNativeVideoSize(Some(&mut w), Some(&mut h));
                // As it is to be seen: the points of some videos are not square.
                if e.GetVideoAspectRatio(Some(&mut x), Some(&mut y)).is_ok() && x > 0 && y > 0 {
                    w = (h as u64 * x as u64 / y as u64) as u32;
                }
            }
            let long = Some(e.GetDuration()).filter(|d| d.is_finite() && *d > 0.0).unwrap_or(0.0);
            let mut b = long.to_le_bytes().to_vec();
            b.extend(w.to_le_bytes());
            b.extend(h.to_le_bytes());
            b.push(video as u8 | (sound as u8) << 1);
            say(META, &b);
            // There is no surface before the engine has been told a size.
            let (w, h) = self.size.unwrap_or((w as i32, h as i32));
            if video && !self.video && size(e, w, h).is_ok() && let Ok(s) = e.GetVideoSwapchainHandle() {
                self.video = true;
                say(SURFACE, &(s.0 as u64).to_le_bytes());
            }
        }
    }

    /// What is in the file but will not be seen or heard.
    fn missing(&mut self, e: &IMFMediaEngineEx) {
        let (video, sound) = unsafe { (e.HasVideo().as_bool(), e.HasAudio().as_bool()) };
        if !video || !sound {
            let tracks = self.tracks();
            for (there, kind, p) in [(video, MFMediaType_Video, Problem::CodecPicture), (sound, MFMediaType_Audio, Problem::CodecSound)] {
                if let Some(t) = tracks.iter().find(|t| !there && t.kind == kind) {
                    problem(p, t.codec);
                }
            }
        }
        if let Some(p) = self.quiet.filter(|_| sound) {
            problem(p, "");
        }
    }

    /// Read a second time, without decoding: the engine does not tell what it left out.
    fn tracks(&self) -> Vec<Track> {
        let read = || unsafe {
            let mf = self.mf.ok_or(E_FAIL)?;
            let bytes = mf.bytes(&self.file)?;
            // The reader finds the kind of file by a name.
            let named: IMFAttributes = bytes.cast()?;
            named.SetString(&MF_BYTESTREAM_ORIGIN_NAME, &HSTRING::from(format!("a.{}", self.kind)))?;
            let r = made(|r| (mf.reader)(bytes.as_raw(), std::ptr::null_mut(), r))?;
            let mut source: Option<IMFMediaSource> = None;
            r.GetServiceForStream(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &GUID::zeroed(), &IMFMediaSource::IID, (&raw mut source).cast())?;
            let inside = source.ok_or(E_FAIL)?.CreatePresentationDescriptor()?;
            let track = |i| {
                let (mut on, mut d) = (BOOL(0), None);
                inside.GetStreamDescriptorByIndex(i, &mut on, &mut d).ok()?;
                let t = r.GetNativeMediaType(i, 0).ok()?;
                Some(Track { kind: t.GetGUID(&MF_MT_MAJOR_TYPE).ok()?, codec: codec(&t.GetGUID(&MF_MT_SUBTYPE).ok()?), protected: d?.GetUINT32(&MF_SD_PROTECTED).unwrap_or(0) != 0 })
            };
            Ok::<_, Error>((0..inside.GetStreamDescriptorCount()?).filter_map(track).collect())
        };
        read().unwrap_or_default()
    }

    /// What cannot be read may well be sound: it is for fm to say what is in the way.
    fn refuse(&self, p: Problem, codec: &str) {
        match self.file.failed() {
            Some(n) => problem(Problem::Unread, &n.to_string()),
            None => problem(p, codec),
        }
    }

    /// Another engine goes on where this one was.
    fn again(&mut self) -> Result<()> {
        (self.from, self.video, self.playing) = (Some(self.told.1.max(0.0)), false, false);
        self.start()
    }

    fn failed(&mut self, kind: MF_MEDIA_ENGINE_ERR, hr: HRESULT) {
        // A device that is gone is not the file's fault. Without one for the sound a video plays on.
        let quiet = match hr {
            MF_E_NO_AUDIO_PLAYBACK_DEVICE => Problem::NoDevice,
            MF_E_AUDIO_PLAYBACK_DEVICE_IN_USE | MF_E_AUDIO_PLAYBACK_DEVICE_INVALIDATED | MF_E_AUDIO_SERVICE_NOT_RUNNING => Problem::Silent,
            _ => Problem::Damaged,
        };
        if quiet != Problem::Damaged {
            if !self.video || self.quiet.replace(quiet).is_some() || self.again().is_err() {
                problem(quiet, "");
            }
            return;
        }
        // The one for the picture is made anew, once.
        if matches!(hr, DXGI_ERROR_DEVICE_REMOVED | DXGI_ERROR_DEVICE_RESET | DXGI_ERROR_DEVICE_HUNG) && !std::mem::replace(&mut self.renewed, true) {
            (self.manager, self.device) = (None, Some(std::thread::spawn(device)));
            if self.again().is_ok() {
                return;
            }
        }
        // (Reading on may wait for a drive that is gone.)
        let tracks = if self.file.failed().is_none() { self.tracks() } else { Vec::new() };
        let there = |k| tracks.iter().find(|t| t.kind == k);
        let (video, sound) = (there(MFMediaType_Video), there(MFMediaType_Audio));
        let p = match hr {
            _ if kind == MF_MEDIA_ENGINE_ERR_ENCRYPTED || tracks.iter().any(|t| t.protected) => Problem::Protected,
            // Then one track without the other.
            MF_E_TOPO_CODEC_NOT_FOUND if video.is_some() && sound.is_some() && self.hide != Some(MFMediaType_Video) => {
                self.hide = Some(if self.hide.is_none() { MFMediaType_Audio } else { MFMediaType_Video });
                match self.start() {
                    Ok(()) => return,
                    Err(_) => Problem::Codec,
                }
            }
            MF_E_TOPO_CODEC_NOT_FOUND => Problem::Codec,
            // Not every Windows has a reader for it.
            MF_E_UNSUPPORTED_BYTESTREAM_TYPE if self.kind == "ogg" => Problem::Unknown,
            _ => Problem::Damaged,
        };
        self.refuse(p, if p == Problem::Codec { video.or(sound).map_or("", |t| t.codec) } else { "" });
    }

    /// Not even an error comes of some readings that fail.
    fn stands(&mut self) {
        if self.file.failed().is_some() && (!self.known || self.play && self.dragged.is_none()) && self.moved.elapsed() >= STANDS {
            self.moved = Instant::now();
            self.refuse(Problem::Damaged, "");
        }
    }

    /// Only when it has moved: what stands still while it should play is for fm to notice. It never
    /// goes back by itself: an engine that has failed says 0, and another one is to go on from here.
    fn tell_time(&mut self) {
        if let Some(e) = self.engine.as_ref().filter(|_| self.playing && self.told.0.elapsed() >= TICK) {
            let t = unsafe { e.GetCurrentTime() };
            self.told.0 = Instant::now();
            if t > self.told.1 {
                (self.told.1, self.moved) = (t, self.told.0);
                say(TIME, &t.to_le_bytes());
            }
        }
    }
}

fn size(e: &IMFMediaEngineEx, w: i32, h: i32) -> Result<()> {
    unsafe { e.UpdateVideoStream(None, Some(&RECT { left: 0, top: 0, right: w, bottom: h }), None) }
}

fn problem(p: Problem, codec: &str) {
    say(PROBLEM, &[&[p as u8], codec.as_bytes()].concat());
}

fn say(kind: u8, what: &[u8]) {
    // When fm is gone the end of the input ends the process.
    let _ = helper::send(kind, what);
}
