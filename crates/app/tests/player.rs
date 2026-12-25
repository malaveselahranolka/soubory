//! `fm --play` (src/playhost.rs) with files made here. Nobody hears anything: the process is silent
//! until it is told a volume, and only 0 is ever told.
#![cfg(all(windows, debug_assertions))]
#[allow(dead_code)]
#[path = "../src/helper.rs"]
mod helper;
#[allow(dead_code)]
#[path = "../src/playhost.rs"]
mod playhost;

use helper::{Child, Frame, Lent};
use playhost::{ALIVE, META, PICTURE, PROBLEM, Problem, SOUGHT, STATE, SURFACE, TIME, container};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Receiver;
use std::os::windows::io::AsRawHandle;
use std::time::Duration;
use windows::Win32::Foundation::{ERROR_LOCK_VIOLATION, HANDLE};
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::Storage::FileSystem::LockFile;

/// For what must come: this machine may be busy with other work for minutes.
const LONG: Duration = Duration::from_secs(300);
const EXE: &str = env!("CARGO_BIN_EXE_fm");

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("fm-player-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
    fn file(&self, name: &str, b: &[u8]) -> PathBuf {
        let p = self.0.join(name);
        std::fs::write(&p, b).unwrap();
        p
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A process with a file open, and what it says.
struct Play {
    c: Child,
    said: Receiver<Frame>,
    lent: Lent,
}

impl Play {
    fn open(p: &Path) -> Play {
        Play::with(p, &[])
    }
    fn with(p: &Path, fakes: &[&str]) -> Play {
        let mut c = Child::start("--play", None, 4096).unwrap();
        let said = c.frames();
        let m = std::fs::metadata(p).unwrap();
        let lent = c.lend(p, m.file_size(), m.last_write_time()).unwrap();
        for f in fakes {
            c.say(&format!("fake {f}")).unwrap();
        }
        c.say(&format!("open {} {}", lent.handle(), m.file_size())).unwrap();
        c.say("volume 0").unwrap();
        c.say("mute 0").unwrap();
        Play { c, said, lent }
    }
    fn say(&mut self, line: &str) {
        self.c.say(line).unwrap();
    }
    /// The next frame of a kind; others before it are passed over, but not a problem.
    fn next(&self, kind: u8) -> Vec<u8> {
        loop {
            let (k, b) = self.said.recv_timeout(LONG).unwrap();
            if k == kind {
                return b;
            }
            assert_ne!(k, PROBLEM, "{:?} {}", Problem::of(b[0]), String::from_utf8_lossy(&b[1..]));
        }
    }
    fn state(&self, s: u8) {
        while self.next(STATE) != [s] {}
    }
    fn seconds(&self, kind: u8) -> f64 {
        f64::from_le_bytes(self.next(kind).try_into().unwrap())
    }
    /// Length, width, height, tracks.
    fn meta(&self) -> (f64, u32, u32, u8) {
        let b = self.next(META);
        (f64::from_le_bytes(b[..8].try_into().unwrap()), u32::from_le_bytes(b[8..12].try_into().unwrap()), u32::from_le_bytes(b[12..16].try_into().unwrap()), b[16])
    }
    fn problem(&self) -> (Problem, String) {
        loop {
            let (k, b) = self.said.recv_timeout(LONG).unwrap();
            if k == PROBLEM {
                return (Problem::of(b[0]).unwrap(), String::from_utf8(b[1..].to_vec()).unwrap());
            }
        }
    }
}

fn chunk(name: &[u8; 4], what: &[u8]) -> Vec<u8> {
    let mut b = [&name[..], &(what.len() as u32).to_le_bytes(), what].concat();
    b.resize(b.len().next_multiple_of(2), 0);
    b
}

fn list(kind: &[u8; 4], what: &[Vec<u8>]) -> Vec<u8> {
    chunk(b"LIST", &[&kind[..], &what.concat()].concat())
}

fn numbers(n: &[u32]) -> Vec<u8> {
    n.iter().flat_map(|n| n.to_le_bytes()).collect()
}

const PCM: u16 = 1;

/// 8000 samples a second, one channel, 16 bits.
fn wave_format(tag: u16) -> Vec<u8> {
    [tag.to_le_bytes().to_vec(), 1u16.to_le_bytes().to_vec(), numbers(&[8000, 16000]), numbers(&[2 | 16 << 16])].concat()
}

/// Silence.
fn wav(tag: u16, seconds: usize) -> Vec<u8> {
    chunk(b"RIFF", &[b"WAVE".to_vec(), chunk(b"fmt ", &wave_format(tag)), chunk(b"data", &vec![0; seconds * 16000])].concat())
}

/// Ten uncompressed pictures of 64 × 48 points a second, with silence.
fn avi(letters: &[u8; 4], tag: u16, seconds: usize) -> Vec<u8> {
    let (w, h, n) = (64u32, 48u32, seconds as u32 * 10);
    let points = w * h * 3;
    let codec = u32::from_le_bytes(*letters);
    let head = |kind: &[u8; 4], codec, scale, rate, length, size, sample| chunk(b"strh", &[kind.to_vec(), numbers(&[codec, 0, 0, 0, scale, rate, 0, length, size, 0, sample, 0, h << 16 | w])].concat());
    let video = list(b"strl", &[head(b"vids", codec, 1, 10, n, points, 0), chunk(b"strf", &numbers(&[40, w, h, 1 | 24 << 16, codec, points, 0, 0, 0, 0]))]);
    let sound = list(b"strl", &[head(b"auds", 0, 1, 8000, 8000 * seconds as u32, 1600, 2), chunk(b"strf", &wave_format(tag))]);
    let main = chunk(b"avih", &numbers(&[100_000, points * 10, 0, 0x10, n, 0, 2, points, w, h, 0, 0, 0, 0]));
    let (mut movie, mut index) = (Vec::new(), Vec::new());
    for i in 0..n {
        for (name, b) in [(b"00db", vec![i as u8; points as usize]), (b"01wb", vec![0; 1600])] {
            index.extend([name.to_vec(), numbers(&[0x10, 4 + movie.len() as u32, b.len() as u32])].concat());
            movie.extend(chunk(name, &b));
        }
    }
    chunk(b"RIFF", &[b"AVI ".to_vec(), list(b"hdrl", &[main, video, sound]), list(b"movi", &[movie]), chunk(b"idx1", &index)].concat())
}

const RAW: &[u8; 4] = &[0; 4];

#[test]
fn a_file_is_known_by_how_it_begins() {
    let is = |b: &[u8], what: Option<&str>| assert_eq!(container(b), what, "{b:x?}");
    is(b"\0\0\0\x20ftypisom", Some("mp4"));
    is(b"\0\0\x10\0moov", Some("mp4"));
    is(&[0x1A, 0x45, 0xDF, 0xA3, 0], Some("mkv"));
    is(&avi(RAW, PCM, 1), Some("avi"));
    is(&wav(PCM, 1), Some("wav"));
    is(b"RF64\xFF\xFF\xFF\xFFWAVEds64", Some("wav"));
    is(b"OggS\0\x02", Some("ogg"));
    is(b"fLaC\0", Some("flac"));
    is(b"ID3\x04\0", Some("mp3"));
    is(&[0xFF, 0xFB, 0x90, 0x64], Some("mp3"));
    is(&[0xFF, 0xF1, 0x50, 0x80], Some("aac"));
    is(&[0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6], Some("asf"));
    is(&[0, 0, 1, 0xBA, 0x44], Some("mpg"));
    let packets = |first: usize, size: usize| (0..1024).map(|i| if i % size == first { 0x47 } else { 0 }).collect::<Vec<u8>>();
    is(&packets(0, 188), Some("ts"));
    is(&packets(4, 192), Some("m2ts"));
    // A playlist would have Windows ask for what stands in it.
    for text in ["#EXTM3U\n", "[playlist]\n", "<?xml version=\"1.0\"?>", "<asx version=\"3.0\">", "[Reference]\n"] {
        is(text.as_bytes(), None);
        is(&[&[0xEF, 0xBB, 0xBF], text.as_bytes()].concat(), None);
        is(&[0xFF, 0xFE].into_iter().chain(text.encode_utf16().flat_map(u16::to_le_bytes)).collect::<Vec<u8>>(), None);
        is(&[0xFE, 0xFF].into_iter().chain(text.encode_utf16().flat_map(u16::to_be_bytes)).collect::<Vec<u8>>(), None);
    }
    for other in [&b"MThd\0\0\0\x06"[..], b"RIFF\0\0\0\0RMIDdata", b"FORM\0\0\0\0AIFF", b"FLV\x01\x05", b"MAC \x96\x0F", b"wvpk", b"#!AMR\n", b"PK\x03\x04", b"", b"\xFF", b"G"] {
        is(other, None);
    }
}

#[test]
fn a_sound_plays_pauses_moves_and_ends() {
    let d = Dir::new("sound");
    let mut p = Play::open(&d.file("ticho.wav", &wav(PCM, 3)));
    let (long, w, h, tracks) = p.meta();
    assert!((long - 3.0).abs() < 0.1 && (w, h, tracks) == (0, 0, 2), "{long} {w} {h} {tracks}");
    p.say("play");
    p.state(1);
    // The time goes on by itself.
    let from = p.seconds(TIME);
    while p.seconds(TIME) <= from {}
    p.say("pause");
    p.state(0);
    p.say("seek 1.5 1");
    let at = p.seconds(SOUGHT);
    assert!((at - 1.5).abs() < 0.1, "{at}");
    // It stays paused, and then goes on from there to the end.
    p.say("play");
    p.state(1);
    assert!(p.seconds(TIME) >= 1.4);
    p.state(2);
    // Once more from the beginning.
    p.say("play");
    p.state(1);
    assert!(p.seconds(TIME) < 1.4);
}

/// fm waits for an answer to each, also where nothing changes at once.
/// Its length is known, so the position can be dragged, and it has only been told to play.
#[test]
fn a_drag_before_it_plays_lets_it_play() {
    let d = Dir::new("early");
    let mut p = Play::open(&d.file("ticho.wav", &wav(PCM, 30)));
    p.meta();
    p.say("play");
    p.say("seek 1 0");
    p.seconds(SOUGHT);
    p.say("seek 2 1");
    p.state(1);
    // Paused meanwhile, it stays so.
    p.say("seek 3 0");
    p.say("pause");
    p.state(0);
    p.say("seek 4 1");
    while p.seconds(SOUGHT) < 3.9 {}
    p.say("play");
    p.state(1);
}

#[test]
fn play_and_pause_are_always_answered() {
    let d = Dir::new("answers");
    let mut p = Play::open(&d.file("ticho.wav", &wav(PCM, 30)));
    p.meta();
    p.say("pause");
    p.state(0);
    p.say("play");
    p.state(1);
    // While the position is dragged; it goes on so when that is let go.
    p.say("seek 5 0");
    p.seconds(SOUGHT);
    for (line, s) in [("pause", 0), ("play", 1), ("pause", 0)] {
        p.say(line);
        p.state(s);
    }
    p.say("seek 6 1");
    p.seconds(SOUGHT);
    p.say("play");
    p.state(1);
    while p.seconds(TIME) < 6.5 {}
}

#[test]
fn a_video_has_a_surface_and_a_first_picture() {
    let d = Dir::new("video");
    // The name does not matter, only what is in it.
    let mut p = Play::open(&d.file("obraz.txt", &avi(RAW, PCM, 3)));
    let (long, w, h, tracks) = p.meta();
    assert!((long - 3.0).abs() < 0.2 && (w, h, tracks) == (64, 48, 3), "{long} {w} {h} {tracks}");
    let surface = u64::from_le_bytes(p.next(SURFACE).try_into().unwrap()) as usize;
    assert!(p.c.copy(surface).is_some());
    p.next(PICTURE);
    p.say("size 400 300");
    p.say("play");
    p.state(1);
    // The position is dragged: many places, and then the one it was let go at.
    for i in 0..5 {
        p.say(&format!("seek {} 0", i as f64 * 0.5));
        p.seconds(SOUGHT);
    }
    p.say("seek 1.2 1");
    while (p.seconds(SOUGHT) - 1.2).abs() > 0.11 {}
    // It played before and does so again.
    p.state(1);
    p.state(2);
}

#[test]
fn what_windows_has_no_codec_for_is_named() {
    let d = Dir::new("codec");
    let of = |name: &str, b: Vec<u8>| Play::open(&d.file(name, &b));
    // What can be played plays without the rest.
    let mut p = of("obraz.avi", avi(b"ap4h", PCM, 1));
    p.say("play");
    assert_eq!(p.problem(), (Problem::CodecPicture, "ProRes".into()));
    p.state(1);
    p.state(2);
    let p = of("jiny.avi", avi(b"XYZ1", PCM, 1));
    assert_eq!(p.meta().3, 2);
    assert_eq!(p.problem(), (Problem::CodecPicture, String::new()));
    let mut p = of("zvuk.avi", avi(RAW, 0x2001, 1));
    p.say("play");
    assert_eq!(p.meta().3, 1);
    assert_eq!(p.problem(), (Problem::CodecSound, "DTS".into()));
    p.next(PICTURE);
    p.state(2);
    // Nothing of it can be.
    assert_eq!(of("nic.avi", avi(b"ap4h", 0x2001, 1)).problem(), (Problem::Codec, "ProRes".into()));
    assert_eq!(of("nic.wav", wav(0x2001, 1)).problem(), (Problem::Codec, "DTS".into()));
}

#[test]
fn a_file_that_does_not_play_says_why() {
    let d = Dir::new("why");
    // Cut off before its table: a download that was given up.
    let cut = d.file("useknute.mp4", &[&b"\0\0\0\x18ftypmp42\0\0\0\0mp42isom\0\0\xFF\0mdat"[..], &[7; 9000]].concat());
    assert_eq!(Play::open(&cut).problem().0, Problem::Damaged);
    assert_eq!(Play::open(&d.file("hlava.wav", &wav(PCM, 1)[..44])).problem().0, Problem::Damaged);
    // Refused before anything of Media Foundation is loaded.
    let list = d.file("seznam.mp4", b"#EXTM3U\n#EXTINF:5,\nnic.ts\n");
    assert_eq!(Play::with(&list, &["FM_FAKE_NO_MF"]).problem().0, Problem::Unknown);
    assert_eq!(Play::open(&d.file("prazdny.mp4", b"")).problem().0, Problem::Unknown);
    // Windows N.
    let sound = d.file("ticho.wav", &wav(PCM, 1));
    assert_eq!(Play::with(&sound, &["FM_FAKE_NO_MF"]).problem().0, Problem::NoPlayer);
}

#[test]
fn a_video_plays_without_a_device_for_sound() {
    let d = Dir::new("device");
    let mut p = Play::with(&d.file("obraz.avi", &avi(RAW, PCM, 1)), &["FM_FAKE_NO_SOUND"]);
    p.say("play");
    assert_eq!(p.problem().0, Problem::NoDevice);
    p.state(2);
}

/// Headphones that are pulled out while it plays, a driver of the screen that starts anew (the
/// process is told of it here).
#[test]
fn a_video_plays_on_when_a_device_goes() {
    let d = Dir::new("unplugged");
    let video = d.file("obraz.avi", &avi(RAW, PCM, 4));
    let gone = |code: windows::core::HRESULT| format!("fail {}", code.0 as u32);
    for (code, says) in [(MF_E_NO_AUDIO_PLAYBACK_DEVICE, Some(Problem::NoDevice)), (MF_E_AUDIO_PLAYBACK_DEVICE_IN_USE, Some(Problem::Silent)), (DXGI_ERROR_DEVICE_REMOVED, None)] {
        let mut p = Play::open(&video);
        p.next(SURFACE);
        p.say("size 400 300");
        p.say("play");
        while p.seconds(TIME) < 1.0 {}
        p.say(&gone(code));
        // The new engine draws on a surface of its own, and goes on from there.
        p.next(SURFACE);
        if let Some(says) = says {
            assert_eq!(p.problem().0, says);
        }
        assert!(p.seconds(SOUGHT) >= 1.0);
        assert!(p.seconds(TIME) >= 1.0);
        p.state(2);
    }
    // Paused it stays paused, at its place.
    let mut p = Play::open(&video);
    p.say("play");
    while p.seconds(TIME) < 1.0 {}
    p.say("pause");
    p.state(0);
    p.say(&gone(MF_E_NO_AUDIO_PLAYBACK_DEVICE));
    p.next(SURFACE);
    p.problem();
    assert!(p.seconds(SOUGHT) >= 1.0);
    while let Ok((k, _)) = p.said.recv_timeout(Duration::from_secs(1)) {
        assert!(k != TIME && k != STATE);
    }
    p.say("play");
    p.state(2);
    // A sound has nothing left.
    let sound = d.file("ticho.wav", &wav(PCM, 4));
    for (code, says) in [(MF_E_NO_AUDIO_PLAYBACK_DEVICE, Problem::NoDevice), (MF_E_AUDIO_PLAYBACK_DEVICE_INVALIDATED, Problem::Silent)] {
        let mut p = Play::open(&sound);
        p.say("play");
        p.state(1);
        p.say(&gone(code));
        assert_eq!(p.problem().0, says);
    }
}

/// Another program has this part of the file to itself: reading it fails, and the file is sound.
fn locked(p: &Path, from: u32, size: u32) -> std::fs::File {
    let f = std::fs::File::options().read(true).write(true).open(p).unwrap();
    unsafe { LockFile(HANDLE(f.as_raw_handle()), from, 0, size, 0).unwrap() };
    f
}

#[test]
fn a_file_that_cannot_be_read_is_not_called_damaged() {
    let d = Dir::new("unread");
    let sound = d.file("ticho.wav", &wav(PCM, 60));
    // Its first bytes; its middle, which comes to be read while it plays.
    for from in [0, 400_000] {
        let _held = locked(&sound, from, 100);
        let mut p = Play::open(&sound);
        p.say("play");
        assert_eq!(p.problem(), (Problem::Unread, ERROR_LOCK_VIOLATION.0.to_string()), "{from}");
    }
    let mut p = Play::open(&sound);
    p.say("play");
    p.state(1);
}

#[test]
fn a_file_taken_back_is_free_at_once() {
    let d = Dir::new("free");
    let folder = d.0.join("složka");
    std::fs::create_dir(&folder).unwrap();
    let f = folder.join("video.avi");
    std::fs::write(&f, avi(RAW, PCM, 60)).unwrap();
    let mut p = Play::open(&f);
    p.say("play");
    p.state(1);
    p.seconds(TIME);
    // Its folder cannot be renamed while the process has the file.
    assert!(std::fs::rename(&folder, d.0.join("jinak")).is_err());
    p.lent.take_back();
    std::fs::rename(&folder, d.0.join("jinak")).unwrap();
    let f = d.0.join("jinak/video.avi");
    assert!(std::fs::File::options().read(true).write(true).share_mode(0).open(&f).is_ok());
    std::fs::remove_file(f).unwrap();
}

#[test]
fn it_ends_with_fm() {
    let start = || Command::new(EXE).arg("--play").stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
    let mut c = start();
    drop(c.stdin.take());
    assert!(c.wait().unwrap().success());
    // Also when the engine does not answer.
    let mut c = start();
    std::io::Write::write_all(c.stdin.as_mut().unwrap(), b"hang\n").unwrap();
    drop(c.stdin.take());
    assert!(c.wait().unwrap().success());
}

#[test]
fn a_crash_ends_what_it_says() {
    let d = Dir::new("crash");
    let mut p = Play::open(&d.file("ticho.wav", &wav(PCM, 1)));
    p.next(ALIVE);
    p.meta();
    p.say("crash");
    while p.said.recv_timeout(LONG).is_ok() {}
}
