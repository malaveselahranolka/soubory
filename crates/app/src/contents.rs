//! What files say, for the search scope „Obsah souborů“. Text files are read here. Documents
//! (Word, Excel, PowerPoint, PDF, …) are read by Windows' own components in a second fm process:
//! a damaged document that crashes or hangs them costs that process, not the windows.
use crate::fsys::{Entry, wide_path};
use fm_index::CancelToken;
use std::io::{BufRead, Read, Write};
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::Win32::Storage::IndexServer::*;
use windows::Win32::Storage::Packaging::Opc::*;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::PropertiesSystem::IInitializeWithStream;
use windows::Win32::UI::Shell::SHCreateStreamOnFileEx;
use windows::core::{GUID, Interface, PCWSTR};

/// Larger text files are not read.
const TEXT_MAX: u64 = 64 << 20;
/// Characters taken from one document.
const DOC_MAX: usize = 16 << 20;
/// A document that takes longer is given up, with the process that reads it.
const DOC_WAIT: Duration = Duration::from_secs(20);

/// Office documents: zip packages of XML parts, read by Windows' packaging component.
const PACKAGES: &[&str] = &["docx", "docm", "dotx", "xlsx", "xlsm", "pptx", "pptm", "ppsx"];
/// Read by the text filter Windows has for them, if it does.
const FILTERED: &[&str] = &["pdf", "doc", "dot", "xls", "ppt", "pps", "rtf", "msg", "eml", "mht", "mhtml"];
/// Never text.
const BINARY: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "bmp", "tif", "tiff", "webp", "heic", "avif", "ico", "psd", "raw", "cr2", "cr3", "nef", "arw", "dng", "mp3", "m4a", "wav", "flac", "ogg", "opus", "wma", "aac", "mp4", "m4v", "mov",
    "mkv", "avi", "wmv", "webm", "mpg", "mpeg", "zip", "rar", "7z", "gz", "tgz", "bz2", "xz", "zst", "cab", "iso", "img", "vhd", "vhdx", "jar", "exe", "dll", "sys", "msi", "msix", "appx", "pdb", "lib", "obj", "ttf", "otf",
    "woff", "woff2", "db", "sqlite", "bin", "pak", "ods", "odt", "odp", "epub",
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Look {
    Yes,
    No,
    /// In use, damaged, or not permitted.
    Unread,
    /// Only in the cloud: reading it would download it.
    Online,
}

pub struct Reader<'a> {
    /// Folded, single spaces.
    terms: Vec<String>,
    token: &'a CancelToken,
    helper: Option<Helper>,
}

impl<'a> Reader<'a> {
    pub fn new(terms: &[String], token: &'a CancelToken) -> Reader<'a> {
        let terms = terms.iter().map(|t| one_line(&fm_fs::fold(t))).filter(|t| !t.is_empty()).collect();
        Reader { terms, token, helper: None }
    }

    /// Whether `e` has every term in it; always yes without terms.
    pub fn look(&mut self, path: &Path, e: &Entry) -> Look {
        if self.terms.is_empty() {
            return Look::Yes;
        }
        if e.is_dir || e.size == 0 {
            return Look::No;
        }
        let ext = e.ext().to_ascii_lowercase();
        let document = PACKAGES.contains(&ext.as_str()) || FILTERED.contains(&ext.as_str());
        if BINARY.contains(&ext.as_str()) || !document && e.size > TEXT_MAX {
            return Look::No;
        }
        if e.is_placeholder() {
            return Look::Online;
        }
        let text = if document {
            // An owner file of an open document (~$report.docx) is none itself.
            if e.name.starts_with("~$") {
                return Look::No;
            }
            self.document(path)
        } else {
            match read_text(path) {
                Ok(Some(t)) => Some(t),
                Ok(None) => return Look::No,
                Err(_) => None,
            }
        };
        match text {
            Some(t) if self.fits(&t) => Look::Yes,
            Some(_) => Look::No,
            None => Look::Unread,
        }
    }

    fn fits(&self, text: &str) -> bool {
        let folded = fm_fs::fold(text);
        let mut line = None;
        self.terms.iter().all(|t| folded.contains(t.as_str()) || t.contains(' ') && line.get_or_insert_with(|| one_line(&folded)).contains(t.as_str()))
    }

    fn document(&mut self, path: &Path) -> Option<String> {
        if self.helper.is_none() {
            self.helper = Helper::start();
        }
        let r = self.helper.as_mut()?.ask(path, self.token);
        if r.is_err() {
            // Crashed, hung or no longer wanted: the next document gets a new one.
            self.helper = None;
        }
        r.ok().flatten()
    }
}

/// The text of an old Office file for the preview. A stub until the documents branch.
#[allow(dead_code)]
pub fn old_text(_: &crate::preview::Job) -> crate::preview::Made {
    crate::preview::Content::Icon.into()
}

/// White space, line ends included, as single spaces: a phrase may be broken anywhere.
fn one_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for w in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    out
}

/// None for a file that is not text; its beginning tells before the rest is read.
fn read_text(path: &Path) -> std::io::Result<Option<String>> {
    let mut f = std::fs::File::open(path)?;
    let mut b = vec![0; 4096];
    let n = f.read(&mut b)?;
    b.truncate(n);
    if crate::preview::decode_text(&b).is_none() {
        return Ok(None);
    }
    f.take(TEXT_MAX).read_to_end(&mut b)?;
    Ok(crate::preview::decode_text(&b))
}

// ---- the second process ----------------------------------------------------------------------

/// `fm --read-text`: a path per line in, for each a length and its text out ([`serve`]).
struct Helper {
    child: std::process::Child,
    answers: mpsc::Receiver<Option<String>>,
}

impl Helper {
    fn start() -> Option<Helper> {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        let mut child = Command::new(std::env::current_exe().ok()?)
            .arg("--read-text")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(0x0800_4000) // CREATE_NO_WINDOW, BELOW_NORMAL_PRIORITY_CLASS
            .spawn()
            .ok()?;
        let mut out = child.stdout.take()?;
        let (tx, answers) = mpsc::channel();
        std::thread::spawn(move || {
            let mut len = [0; 4];
            while out.read_exact(&mut len).is_ok() {
                let n = u32::from_le_bytes(len);
                let mut b = vec![0; if n == u32::MAX { 0 } else { n as usize }];
                if out.read_exact(&mut b).is_err() || tx.send((n != u32::MAX).then(|| String::from_utf8_lossy(&b).into_owned())).is_err() {
                    break;
                }
            }
        });
        Some(Helper { child, answers })
    }

    /// Err: the helper is of no more use.
    fn ask(&mut self, path: &Path, token: &CancelToken) -> Result<Option<String>, ()> {
        let line = format!("{}\n", path.to_string_lossy());
        self.child.stdin.as_mut().ok_or(())?.write_all(line.as_bytes()).map_err(|_| ())?;
        let start = Instant::now();
        loop {
            match self.answers.recv_timeout(Duration::from_millis(50)) {
                Ok(t) => return Ok(t),
                Err(mpsc::RecvTimeoutError::Timeout) if !token.is_cancelled() && start.elapsed() < DOC_WAIT => {}
                Err(_) => return Err(()),
            }
        }
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The helper process (`main`). Ends with its input, so also when fm is gone.
pub fn serve() -> i32 {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        // A crash here is expected of damaged files: no error window.
        windows::Win32::System::Diagnostics::Debug::SetErrorMode(windows::Win32::System::Diagnostics::Debug::SEM_NOGPFAULTERRORBOX | windows::Win32::System::Diagnostics::Debug::SEM_FAILCRITICALERRORS);
    }
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let text = document_text(Path::new(&line));
        let n = text.as_ref().map_or(u32::MAX, |t| t.len() as u32);
        let sent = out.write_all(&n.to_le_bytes()).and_then(|()| out.write_all(text.unwrap_or_default().as_bytes())).and_then(|()| out.flush());
        if sent.is_err() {
            break;
        }
    }
    0
}

fn document_text(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    if PACKAGES.contains(&ext.as_str()) { package_text(path).ok() } else { filter_text(path, &ext) }
}

/// The parts of an Office document that hold its text.
fn has_text(part: &str) -> bool {
    let p = part.to_ascii_lowercase();
    let Some((dir, file)) = p.trim_start_matches('/').rsplit_once('/') else { return false };
    file.ends_with(".xml")
        && match dir {
            "word" => ["document", "footnotes", "endnotes", "comments", "header", "footer"].iter().any(|n| file.starts_with(n)),
            "xl" => file == "sharedstrings.xml",
            "xl/worksheets" | "ppt/slides" | "ppt/notesslides" => true,
            _ => false,
        }
}

fn package_text(path: &Path) -> windows::core::Result<String> {
    let mut text = String::new();
    unsafe {
        let factory: IOpcFactory = CoCreateInstance(&OpcFactory, None, CLSCTX_INPROC_SERVER)?;
        let w = wide_path(path);
        let file = factory.CreateStreamOnFile(PCWSTR(w.as_ptr()), OPC_STREAM_IO_READ, std::ptr::null(), 0)?;
        let parts = factory.ReadPackageFromStream(&file, OPC_READ_DEFAULT)?.GetPartSet()?.GetEnumerator()?;
        while parts.MoveNext()?.as_bool() && text.len() < DOC_MAX {
            let part = parts.GetCurrent()?;
            let name = part.GetName()?.GetAbsoluteUri().or_else(|_| part.GetName()?.GetPath())?.to_string();
            let name = name.split_once("//").map_or(name.as_str(), |(_, r)| r.find('/').map_or("", |i| &r[i..]));
            if !has_text(name) {
                continue;
            }
            let s = part.GetContentStream()?;
            let (mut xml, mut buf) = (Vec::new(), vec![0u8; 1 << 16]);
            loop {
                let mut n = 0;
                s.Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&mut n)).ok()?;
                if n == 0 || xml.len() > 4 * DOC_MAX {
                    break;
                }
                xml.extend_from_slice(&buf[..n as usize]);
            }
            strip_xml(&String::from_utf8_lossy(&xml), &mut text);
            text.push('\n');
        }
    }
    Ok(text)
}

/// The text between the tags. Word splits words into runs, so a tag separates nothing unless it
/// ends a paragraph, a cell or a string.
fn strip_xml(xml: &str, out: &mut String) {
    let mut rest = xml;
    while let Some(i) = rest.find('<') {
        unescape(&rest[..i], out);
        let Some(j) = rest[i..].find('>') else { return };
        let tag = &rest[i + 1..i + j];
        let name = tag.trim_end_matches('/').split_whitespace().next().unwrap_or("");
        if matches!(name, "/w:p" | "/a:p" | "/si" | "/c" | "/v" | "/t" | "w:br" | "w:tab" | "w:cr" | "a:br") {
            out.push(' ');
        }
        rest = &rest[i + j + 1..];
    }
    unescape(rest, out);
}

fn unescape(s: &str, out: &mut String) {
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(j) = rest.find(';').filter(|&j| j < 12) else { break };
        let e = &rest[1..j];
        let c = match e {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => e.strip_prefix("#x").map_or_else(|| e.strip_prefix('#').and_then(|n| n.parse().ok()), |h| u32::from_str_radix(h, 16).ok()).and_then(char::from_u32),
        };
        match c {
            Some(c) => out.push(c),
            None => out.push_str(&rest[..=j]),
        }
        rest = &rest[j + 1..];
    }
    out.push_str(rest);
}

/// Text by the IFilter registered for the type.
fn filter_text(path: &Path, ext: &str) -> Option<String> {
    let class = windows_filter(ext)?;
    let mut text = String::new();
    unsafe {
        let f: IFilter = CoCreateInstance(&class, None, CLSCTX_INPROC_SERVER).ok()?;
        let w = wide_path(path);
        let open = || SHCreateStreamOnFileEx(PCWSTR(w.as_ptr()), STGM_READ.0 | STGM_SHARE_DENY_NONE.0, 0, false, None);
        // The PDF filter takes a stream the property system's way, older ones the others.
        let ready = if let Ok(i) = f.cast::<IInitializeWithStream>() {
            open().and_then(|s| i.Initialize(&s, STGM_READ.0))
        } else if let Ok(i) = f.cast::<IPersistStream>() {
            open().and_then(|s| i.Load(&s))
        } else {
            f.cast::<IPersistFile>().and_then(|i| i.Load(PCWSTR(w.as_ptr()), STGM_READ))
        };
        ready.ok()?;
        let mut flags = 0;
        let init = IFILTER_INIT_CANON_PARAGRAPHS.0 | IFILTER_INIT_CANON_HYPHENS.0 | IFILTER_INIT_CANON_SPACES.0 | IFILTER_INIT_APPLY_INDEX_ATTRIBUTES.0;
        if f.Init(init as u32, &[], &mut flags) < 0 {
            return None;
        }
        let mut errors = 0;
        while text.len() < DOC_MAX && errors < 100 {
            let mut chunk = STAT_CHUNK::default();
            let r = f.GetChunk(&mut chunk);
            if r == FILTER_E_END_OF_CHUNKS.0 {
                break;
            }
            if r < 0 {
                // An embedded object or a locked part; the rest may still be readable.
                errors += 1;
                continue;
            }
            if chunk.flags.0 & CHUNK_TEXT.0 == 0 {
                continue;
            }
            if chunk.breakType != CHUNK_NO_BREAK {
                text.push(' ');
            }
            loop {
                let mut buf = [0u16; 4096];
                let mut n = buf.len() as u32;
                let r = f.GetText(&mut n, windows::core::PWSTR(buf.as_mut_ptr()));
                if r < 0 || n == 0 || text.len() >= DOC_MAX {
                    break;
                }
                text.push_str(&String::from_utf16_lossy(&buf[..(n as usize).min(buf.len())]));
            }
        }
    }
    Some(text)
}

/// The filter Windows itself has for this type. Filters other programs installed are not loaded.
fn windows_filter(ext: &str) -> Option<GUID> {
    use windows::Win32::System::Registry::*;
    let get = |key: &str| -> Option<String> {
        let k = crate::fsys::wide(key);
        let mut buf = [0u16; 520];
        let mut n = std::mem::size_of_val(&buf) as u32;
        let r = unsafe { RegGetValueW(HKEY_CLASSES_ROOT, PCWSTR(k.as_ptr()), None, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut n)) };
        r.is_ok().then(|| String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)]))
    };
    let handler = get(&format!(r".{ext}\PersistentHandler")).or_else(|| {
        let class = get(&format!(r"{}\CLSID", get(&format!(".{ext}"))?))?;
        get(&format!(r"CLSID\{class}\PersistentHandler"))
    })?;
    let filter = get(&format!(r"CLSID\{handler}\PersistentAddinsRegistered\{{89BCB740-6119-101A-BCB7-00DD010655AF}}"))?;
    let dll = crate::win::expand_env(&get(&format!(r"CLSID\{filter}\InprocServer32"))?).to_lowercase();
    let system = format!(r"{}\system32\", std::env::var("SystemRoot").ok()?).to_lowercase();
    let w = crate::fsys::wide(&filter);
    (dll.starts_with(&system) || !dll.contains('\\')).then(|| unsafe { CLSIDFromString(PCWSTR(w.as_ptr())).ok() })?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_of_xml_parts() {
        let mut s = String::new();
        strip_xml("<w:p><w:r><w:t>Fak</w:t></w:r><w:r><w:t xml:space=\"preserve\">tura </w:t></w:r></w:p><w:p><w:t>&#268;&#xE1;stka &lt; 5 &amp; v&#237;c</w:t></w:p>", &mut s);
        assert_eq!(one_line(&s), "Faktura Částka < 5 & víc");
        let mut s = String::new();
        strip_xml("<si><t>Leden</t></si><si><t>Únor</t></si>", &mut s);
        assert_eq!(one_line(&s), "Leden Únor");
        assert!(has_text("/word/document.xml") && has_text("/xl/worksheets/sheet1.xml") && has_text("/ppt/slides/slide12.xml"));
        assert!(!has_text("/word/styles.xml") && !has_text("/docProps/app.xml") && !has_text("/word/_rels/document.xml.rels"));
    }

    #[test]
    fn windows_filters_read_documents() {
        let f = std::env::temp_dir().join(format!("fm-filter-{}.rtf", std::process::id()));
        std::fs::write(&f, r"{\rtf1\ansi\ansicpg1250\deff0{\fonttbl{\f0\fnil Arial;}}\pard\f0 V\'e1\'9een\'e1 smlouva\par}").unwrap();
        let t = std::thread::spawn({
            let f = f.clone();
            move || unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                document_text(&f)
            }
        })
        .join()
        .unwrap();
        let _ = std::fs::remove_file(&f);
        assert_eq!(one_line(&t.unwrap()), "Vážená smlouva");
    }

    #[test]
    fn a_crashed_or_missing_helper_only_loses_its_document() {
        // This test program is no fm: started as a helper it ends without an answer.
        let token = CancelToken::new();
        let mut r = Reader::new(&["x".into()], &token);
        assert_eq!(r.document(Path::new(r"C:\nic.docx")), None);
        assert!(r.helper.is_none());
    }
}
