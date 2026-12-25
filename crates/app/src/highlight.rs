//! Colours for code in the preview: one small lexer with a table per language. It does not
//! understand a program, it tells comments, strings, numbers, keywords and keys apart, which is
//! what the eye looks for. Data, style sheets, markup and diffs have their own few rules below.
//!
//! A string that has no end is one until its line ends, so a mistake (or a language the table does
//! not know quite) costs one line and not the rest of the file.
use crate::flow::{Look, Para, Piece, Style, WHOLE, blocks};
use std::collections::HashSet;
use std::ops::Range;

/// What a piece of code is; [`crate::theme::Theme::code`] has its colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Keyword,
    Text,
    Number,
    Comment,
    /// Keys and tags.
    Key,
    Added,
    Removed,
}

/// A text cut for [`crate::flow::Flow`], with its colours. `lang` is an extension, or the name a
/// Markdown fence gives; one that is not known has none.
pub fn pieces(look: Look, lang: &str, text: &str) -> Vec<Piece> {
    cut(Para { spans: spans(lang, text), ..Para::new(look, text) })
}

/// A paragraph of any length as pieces of a good one, cut at line ends or between words. The mark
/// stands at the first.
pub fn cut(mut p: Para) -> Vec<Piece> {
    if !matches!(p.look, Look::Mono | Look::Code) {
        p.text = at_words(p.text);
    }
    p.spans.sort_by_key(|s| s.0.start);
    let ranges = blocks(&p.text);
    if ranges.len() < 2 {
        return vec![Piece::Text(p)];
    }
    // A piece may begin with a word of the other direction.
    let rtl = Some(p.from_right());
    let mut out: Vec<Para> = ranges.iter().map(|r| Para { level: p.level, quote: p.quote, rtl, ..Para::new(p.look, &p.text[r.clone()]) }).collect();
    out[0].mark = p.mark;
    let mut k = 0;
    for (s, style) in p.spans {
        while k + 1 < ranges.len() && ranges[k].end <= s.start {
            k += 1;
        }
        // A long comment goes on in the next ones.
        for (r, p) in ranges[k..].iter().zip(&mut out[k..]).take_while(|x| x.0.start < s.end) {
            let (from, to) = (s.start.max(r.start), s.end.min(r.end));
            if from < to {
                p.spans.push((from - r.start..to - r.start, style));
            }
        }
    }
    out.into_iter().map(Piece::Text).collect()
}

/// Line ends for [`blocks`] in place of some spaces.
fn at_words(text: String) -> String {
    const PART: usize = WHOLE / 2;
    let mut b = text.into_bytes();
    let mut from = 0;
    while b.len() - from > PART {
        match b[from..from + PART].iter().rposition(|&c| c == b' ') {
            Some(n) => {
                b[from + n] = b'\n';
                from += n + 1;
            }
            None => from += PART,
        }
    }
    String::from_utf8(b).unwrap_or_default()
}

/// The coloured parts of `text`, in order and apart from one another.
fn spans(lang: &str, text: &str) -> Vec<(Range<usize>, Style)> {
    let Some(l) = LANGS.iter().find(|l| l.names.contains(&lang)) else { return Vec::new() };
    let mut p = Pen { t: text, at: 0, end: text.len(), out: Vec::new() };
    match l.kind {
        // A page with PHP in it, or a fence with nothing else.
        Kind::Php if text.contains("<?") => markup(&mut p, true),
        Kind::Code | Kind::Php => code(l, &mut p),
        Kind::Data => data(l, &mut p),
        Kind::Css => css(l, &mut p),
        Kind::Markup => markup(&mut p, false),
        Kind::Diff => diff(&mut p),
    }
    p.out
}

// ---- the languages --------------------------------------------------------------------------------

enum Kind {
    Code,
    Php,
    Data,
    Css,
    Markup,
    Diff,
}

struct Lang {
    /// Extensions, and the names Markdown has for it.
    names: &'static [&'static str],
    kind: Kind,
    /// A comment to the end of the line.
    line: &'static [&'static str],
    block: &'static [(&'static str, &'static str)],
    /// Strings that end with their line at the latest.
    quotes: &'static [u8],
    /// Strings over more lines, and whether a backslash takes the meaning from their end.
    long: &'static [(&'static str, &'static str, bool)],
    words: &'static str,
    rules: u8,
}

/// Keywords in capitals too.
const ANY_CASE: u8 = 1;
/// `/…/` may be a string.
const REGEX: u8 = 2;
/// `'a` is a lifetime unless it is a letter in quotes.
const TICK: u8 = 4;
/// Shells: `-`, `.` and `/` belong to a word, and a comment begins only where a word could.
const WORDY: u8 = 8;
/// A backslash in a string is just a backslash.
const RAW: u8 = 16;
/// `#word` is a directive.
const DIRECTIVE: u8 = 32;
/// Data: `=` stands after a key, `[…]` on a line of its own is a section.
const EQUALS: u8 = 64;
/// Data: values in brackets, with commas between them.
const LISTS: u8 = 128;

const C: Lang = Lang { names: &[], kind: Kind::Code, line: &["//"], block: &[("/*", "*/")], quotes: b"\"'", long: &[], words: "", rules: 0 };
const SCRIPT: Lang = Lang { line: &["#"], block: &[], ..C };
const DATA: Lang = Lang { kind: Kind::Data, words: "true false null yes no on off ~", rules: ANY_CASE | LISTS, ..SCRIPT };
const THREE: &[(&str, &str, bool)] = &[("\"\"\"", "\"\"\"", true), ("'''", "'''", true)];

static JS: Lang = Lang {
    names: &["js", "mjs", "cjs", "jsx", "ts", "tsx", "javascript", "typescript", "node"],
    long: &[("`", "`", true)],
    words: "as async await boolean break case catch class const continue debugger declare default delete do else enum export extends false finally for from function if implements import in infer instanceof interface keyof let namespace new null of private protected public readonly return satisfies static super switch this throw true try type typeof undefined var void while with yield",
    rules: REGEX,
    ..C
};
static PHP: Lang = Lang {
    names: &["php"],
    kind: Kind::Php,
    // `#[…]` is an attribute.
    line: &["//", "# ", "##"],
    quotes: b"",
    long: &[("\"", "\"", true), ("'", "'", true)],
    words: "abstract and array as bool break callable case catch class clone const continue declare default do echo else elseif empty endfor endforeach endif endswitch endwhile enum extends false final finally float fn for foreach function global goto if implements include include_once instanceof int interface isset list match mixed namespace new null or parent print private protected public readonly require require_once return self static string switch throw trait true try unset use var void while xor yield",
    rules: ANY_CASE,
    ..C
};
static CSS: Lang = Lang { names: &["css"], kind: Kind::Css, line: &[], ..C };
static SCSS: Lang = Lang { names: &["scss", "less", "sass"], kind: Kind::Css, ..C };

static LANGS: &[&Lang] = &[
    &JS,
    &PHP,
    &CSS,
    &SCSS,
    &Lang {
        names: &["rs", "rust"],
        quotes: b"'",
        long: &[("r##\"", "\"##", false), ("r#\"", "\"#", false), ("br#\"", "\"#", false), ("r\"", "\"", false), ("\"", "\"", true)],
        words: "as async await break const continue crate dyn else enum extern false fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait true type unsafe use where while",
        rules: TICK,
        ..C
    },
    &Lang {
        names: &["c", "h", "cpp", "hpp", "c++", "cc", "cxx"],
        long: &[("R\"(", ")\"", false)],
        words: "alignas alignof auto bool break case catch char class const consteval constexpr constinit const_cast continue co_await co_return co_yield decltype default delete do double dynamic_cast else enum explicit export extern false final float for friend goto if inline int long mutable namespace new noexcept nullptr NULL operator override private protected public register reinterpret_cast requires return short signed sizeof static static_assert static_cast struct switch template this thread_local throw true try typedef typeid typename union unsigned using virtual void volatile while",
        rules: DIRECTIVE,
        ..C
    },
    &Lang {
        names: &["cs", "csharp", "c#"],
        long: &[("\"\"\"", "\"\"\"", false), ("@\"", "\"", false)],
        words: "abstract as async await base bool break byte case catch char checked class const continue decimal default delegate do double else enum event explicit extern false finally fixed float for foreach goto if implicit in init int interface internal is lock long namespace new null object operator out override params private protected public readonly record ref required return sbyte sealed short sizeof stackalloc static string struct switch this throw true try typeof uint ulong unchecked unsafe ushort using var virtual void volatile when where while with yield",
        rules: DIRECTIVE,
        ..C
    },
    &Lang {
        names: &["java", "gradle", "groovy"],
        long: THREE,
        words: "abstract as assert boolean break byte case catch char class const continue def default do double else enum extends false final finally float for goto if implements import instanceof int interface long native new null package permits private protected public record return sealed short static strictfp super switch synchronized this throw throws transient true try var void volatile while yield",
        ..C
    },
    &Lang {
        names: &["kt", "kts", "kotlin"],
        long: &[("\"\"\"", "\"\"\"", false)],
        words: "abstract actual annotation as break by catch class companion const constructor continue crossinline do else enum expect external false final finally for fun if import in infix init inline inner interface internal is lateinit noinline null object open operator override package private protected public reified return sealed super suspend tailrec this throw true try typealias val var vararg when where while",
        ..C
    },
    &Lang {
        names: &["go", "golang"],
        long: &[("`", "`", false)],
        words: "bool break byte case chan const continue default defer else error fallthrough false float32 float64 for func go goto if import int int32 int64 interface iota map nil package range return rune select string struct switch true type uint var",
        ..C
    },
    &Lang {
        names: &["swift"],
        long: &[("\"\"\"", "\"\"\"", true), ("#\"", "\"#", false)],
        quotes: b"\"",
        words: "as associatedtype async await break case catch class continue default defer deinit do else enum extension fallthrough false fileprivate final for func guard if import in indirect init inout internal is lazy let mutating nil open operator override private protocol public repeat rethrows return self Self some static struct subscript super switch throw throws true try typealias unowned var weak where while",
        rules: DIRECTIVE,
        ..C
    },
    &Lang {
        names: &["dart"],
        long: THREE,
        words: "abstract as assert async await base bool break case catch class const continue covariant default deferred do double dynamic else enum export extends extension external factory false final finally for if implements import in int interface is late library mixin new null on operator override part required rethrow return sealed static String super switch sync this throw true try typedef var void when while with yield",
        ..C
    },
    &Lang {
        names: &["py", "python", "python3", "py3"],
        long: THREE,
        words: "and as assert async await break class continue def del elif else except False finally for from global if import in is lambda None nonlocal not or pass raise return self True try while with yield",
        ..SCRIPT
    },
    &Lang {
        names: &["rb", "ruby"],
        block: &[("=begin", "=end")],
        quotes: b"\"'`",
        words: "alias and attr_accessor attr_reader begin break case class def do else elsif end ensure false for if in module next nil not or private protected public redo require require_relative rescue retry return self super then true undef unless until when while yield",
        ..SCRIPT
    },
    &Lang {
        names: &["sh", "bash", "zsh", "shell"],
        words: "break case continue do done elif else esac eval exec exit export fi for function if in local readonly return select set shift source then trap until unset while",
        rules: WORDY,
        ..SCRIPT
    },
    &Lang {
        names: &["ps1", "psm1", "powershell", "pwsh", "posh"],
        block: &[("<#", "#>")],
        long: &[("@\"", "\n\"@", false), ("@'", "\n'@", false)],
        words: "begin break catch class continue do dynamicparam else elseif end enum exit filter finally for foreach function if in param process return switch throw trap try until using while $true $false $null -and -or -not -eq -ne -gt -ge -lt -le -like -notlike -match -notmatch -contains -notcontains -in -notin -replace -split -join -is -isnot -as -f",
        rules: WORDY | RAW | ANY_CASE,
        ..SCRIPT
    },
    &Lang {
        names: &["bat", "cmd", "batch"],
        line: &["::", "rem ", "REM ", "Rem "],
        quotes: b"\"",
        words: "call cd copy defined del do echo else endlocal equ errorlevel exist exit for geq goto gtr if in leq lss md mkdir move neq not nul off on pause popd pushd rd ren rmdir set setlocal shift start title type",
        rules: WORDY | RAW | ANY_CASE,
        ..SCRIPT
    },
    &Lang {
        names: &["sql", "mysql", "postgres", "postgresql", "pgsql", "plpgsql", "sqlite", "tsql"],
        line: &["--"],
        quotes: b"'\"`",
        words: "add all alter and any as asc auto_increment autoincrement begin between bigint blob boolean by cascade case cast char check collate column commit constraint create cross current_date current_timestamp cursor database date datetime decimal declare default delete desc distinct double drop each else end except exec execute exists false fetch float for foreign from full function grant group having if ilike in index inner insert int integer intersect interval into is join key language left like limit natural not null numeric offset on or order outer over partition policy primary procedure raise real references replace returning returns revoke right rollback row rows schema select sequence serial set smallint table temporary text then time timestamp timestamptz to transaction trigger true truncate union unique update using uuid values varchar view when where while with",
        rules: RAW | ANY_CASE,
        ..C
    },
    &Lang {
        names: &["lua"],
        line: &["--"],
        block: &[("--[==[", "]==]"), ("--[=[", "]=]"), ("--[[", "]]")],
        long: &[("[==[", "]==]", false), ("[=[", "]=]", false), ("[[", "]]", false)],
        words: "and break do else elseif end false for function goto if in local nil not or repeat return self then true until while",
        ..C
    },
    &Lang { names: &["json", "jsonc", "json5"], line: &["//"], block: &[("/*", "*/")], ..DATA },
    &Lang { names: &["yaml", "yml"], ..DATA },
    &Lang { names: &["toml", "lock"], long: THREE, rules: ANY_CASE | LISTS | EQUALS, ..DATA },
    &Lang { names: &["ini", "cfg", "conf", "properties", "env", "dotenv", "editorconfig", "reg"], line: &["#", ";"], rules: ANY_CASE | EQUALS | RAW, ..DATA },
    &Lang { names: &["html", "htm", "xml", "svg", "vue", "svelte", "xhtml"], kind: Kind::Markup, ..C },
    &Lang { names: &["diff", "patch"], kind: Kind::Diff, ..C },
];

// ---- the lexer ------------------------------------------------------------------------------------

struct Pen<'a> {
    t: &'a str,
    at: usize,
    /// Of the text, or of a script inside a page.
    end: usize,
    out: Vec<(Range<usize>, Style)>,
}

impl Pen<'_> {
    /// 0 past the end.
    fn byte(&self, i: usize) -> u8 {
        if i < self.end { self.t.as_bytes()[i] } else { 0 }
    }

    fn on(&self, s: &str) -> bool {
        self.t.as_bytes()[self.at..self.end].starts_with(s.as_bytes())
    }

    /// Colours what stands before `to` and goes on from there.
    fn ink(&mut self, to: usize, c: Class) {
        if to > self.at {
            self.out.push((self.at..to, Style::Ink(c)));
        }
        self.at = to;
    }

    fn line(&self) -> usize {
        self.run(self.at, |c| c != b'\n')
    }

    /// The first byte that is not `f`.
    fn run(&self, from: usize, f: impl Fn(u8) -> bool) -> usize {
        self.t.as_bytes()[from..self.end].iter().position(|&c| !f(c)).map_or(self.end, |n| from + n)
    }

    /// Behind the next `close`, or the end.
    fn closing(&self, close: &str, from: usize, escapes: bool) -> usize {
        let mut i = from;
        while let Some(n) = self.t[i..self.end].find(close).map(|n| i + n) {
            let slashes = self.t.as_bytes()[from..n].iter().rev().take_while(|&&c| c == b'\\').count();
            if !escapes || slashes % 2 == 0 {
                return n + close.len();
            }
            i = n + 1;
        }
        self.end
    }

    /// Behind the string that begins here, or the end of its line.
    fn quoted(&self, escapes: bool) -> usize {
        let q = self.byte(self.at);
        let mut i = self.at + 1;
        while i < self.end && self.byte(i) != b'\n' {
            i += match self.byte(i) {
                c if c == q => return i + 1,
                // Also of a line end, which may have two characters: the string goes on there.
                b'\\' if escapes => 2 + (self.byte(i + 1) == b'\r') as usize,
                _ => 1,
            };
        }
        i.min(self.end)
    }

    /// A comment, or a string over more lines.
    fn long(&mut self, l: &Lang) -> bool {
        if let Some((open, close)) = l.block.iter().find(|x| self.on(x.0)) {
            self.ink(self.closing(close, self.at + open.len(), false), Class::Comment);
        } else if let Some((open, close, escapes)) = l.long.iter().find(|x| self.on(x.0)) {
            self.ink(self.closing(close, self.at + open.len(), *escapes), Class::Text);
        } else {
            return false;
        }
        true
    }

    fn number(&self) -> usize {
        let hex = self.byte(self.at) == b'0' && matches!(self.byte(self.at + 1), b'x' | b'X');
        let mut i = self.at + 1;
        while match self.byte(i) {
            b'.' | b'\'' => self.byte(i + 1).is_ascii_digit(),
            b'+' | b'-' => !hex && matches!(self.byte(i - 1), b'e' | b'E') && self.byte(i + 1).is_ascii_digit(),
            c => c.is_ascii_alphanumeric() || c == b'_',
        } {
            i += 1;
        }
        i
    }

    /// Behind the regular expression that may begin here. No further than 1000 bytes: a division
    /// in a long line must not have it searched through each time.
    fn regex(&self) -> Option<usize> {
        let (mut i, mut set) = (self.at + 1, false);
        while i < self.end.min(self.at + 1000) {
            match self.byte(i) {
                b'\n' => return None,
                b'\\' => i += 1,
                b'[' => set = true,
                b']' => set = false,
                b'/' if !set => return Some(self.run(i + 1, |c| c.is_ascii_alphabetic())),
                _ => {}
            }
            i += 1;
        }
        None
    }

    /// Works on the part before `end` with other rules.
    fn inside(&mut self, end: usize, f: impl FnOnce(&mut Self)) {
        let all = std::mem::replace(&mut self.end, end);
        f(self);
        (self.at, self.end) = (end, all);
    }
}

fn code(l: &Lang, p: &mut Pen) {
    let words: HashSet<&str> = l.words.split(' ').collect();
    let has = |rule| l.rules & rule != 0;
    let name = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$') || c >= 0x80 || has(WORDY) && matches!(c, b'-' | b'.' | b'/');
    let start = p.at;
    // After a value `/` divides, anywhere else it begins a regular expression.
    let mut value = false;
    while p.at < p.end {
        let c = p.byte(p.at);
        let before = if p.at == start { b'\n' } else { p.byte(p.at - 1) };
        let next = p.byte(p.at + 1);
        if c.is_ascii_whitespace() {
            p.at += 1;
        } else if l.block.iter().any(|b| p.on(b.0)) {
            p.long(l);
        } else if l.line.iter().any(|s| p.on(s)) && (!has(WORDY) || before.is_ascii_whitespace() || b";(&|@".contains(&before)) {
            p.ink(p.line(), Class::Comment);
        } else if p.long(l) {
            value = true;
        } else if c == b'\'' && has(TICK) && next != b'\\' && p.t[p.at + 1..p.end].chars().nth(1) != Some('\'') {
            p.at += 1;
        } else if l.quotes.contains(&c) {
            // In a shell nothing has a meaning between '…'.
            p.ink(p.quoted(!has(RAW) && !(has(WORDY) && c == b'\'')), Class::Text);
            value = true;
        } else if c.is_ascii_digit() || c == b'.' && next.is_ascii_digit() && before != b'.' {
            p.ink(p.number(), Class::Number);
            value = true;
        } else if name(c) {
            let to = p.run(p.at, name);
            let w = &p.t[p.at..to];
            let known = words.contains(w) || has(ANY_CASE) && words.contains(w.to_ascii_lowercase().as_str());
            // A member (`e.default`) is none, and neither is `type` used as a name.
            let member = before == b'.' && (p.at < start + 2 || p.byte(p.at - 2) != b'.');
            let keyword = known && !member && (w != "type" || p.byte(to) == b' ' && name(p.byte(to + 1)));
            value = !keyword || matches!(w, "this" | "super" | "null" | "true" | "false" | "undefined");
            if keyword {
                p.ink(to, Class::Keyword);
            }
            p.at = to;
        } else if c == b'#' && has(DIRECTIVE) {
            p.ink(p.run(p.at + 1, |c| c.is_ascii_alphabetic()), Class::Keyword);
        } else if c == b'/' && has(REGEX) && !value && before != b'<' && let Some(to) = p.regex() {
            p.ink(to, Class::Text);
            value = true;
        } else {
            // What a backslash takes the meaning from is no beginning of a string.
            p.at += if c == b'\\' && next.is_ascii_punctuation() { 2 } else { 1 };
            value = matches!(c, b')' | b']' | b'}');
        }
    }
}

/// JSON, YAML, TOML, INI and their kin: keys, and values that are more than words.
fn data(l: &Lang, p: &mut Pen) {
    let words: HashSet<&str> = l.words.split(' ').collect();
    let has = |rule| l.rules & rule != 0;
    let blank = |c: u8| c == b' ' || c == b'\t';
    // Whether a key may stand here, whether the line begins, and how many brackets are open.
    let (mut key, mut fresh, mut depth) = (true, true, 0usize);
    while p.at < p.end {
        let c = p.byte(p.at);
        if c == b'\n' {
            (key, fresh) = (true, true);
        }
        if c.is_ascii_whitespace() {
            p.at += 1;
            continue;
        }
        let first = std::mem::replace(&mut fresh, false);
        // JSON has no space behind the colon when it is packed, and there the key is in quotes.
        let ends = |i: usize| has(EQUALS) && p.byte(i) == b'=' || p.byte(i) == b':' && (i + 1 >= p.end || p.byte(i + 1).is_ascii_whitespace() || !has(EQUALS) && p.byte(i - 1) == b'"');
        if l.line.iter().any(|s| p.on(s)) {
            p.ink(p.line(), Class::Comment);
        } else if first && depth == 0 && c == b'[' && has(EQUALS) && p.t[p.at..p.line()].trim_end().ends_with(']') {
            p.ink(p.line(), Class::Key);
        } else if l.quotes.contains(&c) || l.block.iter().any(|b| p.on(b.0)) {
            let to = p.quoted(!has(RAW) && c == b'"');
            let colon = p.run(to, blank);
            if key && c != b'/' && ends(colon) {
                p.ink(to, Class::Key);
                p.at = colon + 1;
            } else if !p.long(l) {
                p.ink(to, Class::Text);
            }
            key = false;
        } else if has(LISTS) && b"[]{},".contains(&c) {
            depth = match c {
                b'[' | b'{' => depth + 1,
                b',' => depth,
                _ => depth.saturating_sub(1),
            };
            key = c == b'{' || c == b',' && depth > 0;
            p.at += 1;
        } else if key && c == b'-' && blank(p.byte(p.at + 1)) {
            // An item of a list, maybe with a key.
            p.at += 1;
        } else {
            // A comma ends a value only in brackets, a comment only after a space.
            let over = |i: usize| match p.byte(i) {
                b'\n' => true,
                b',' | b']' | b'}' => depth > 0,
                c => blank(c) && l.line.iter().any(|s| p.t.as_bytes()[i + 1..p.end].starts_with(s.as_bytes())),
            };
            let to = (p.at + 1..p.end).find(|&i| over(i) || key && ends(i)).unwrap_or(p.end);
            let s = p.t[p.at..to].trim_end();
            let (end, named) = (p.at + s.len(), key && to < p.end && ends(to));
            if named {
                p.ink(end, Class::Key);
            } else if words.contains(s.to_ascii_lowercase().as_str()) {
                p.ink(end, Class::Keyword);
            } else if numeric(s) {
                p.ink(end, Class::Number);
            }
            p.at = to + named as usize;
            key = false;
        }
    }
}

/// A number, a date, a version or an address of digits.
fn numeric(s: &str) -> bool {
    let n = s.trim_start_matches(['-', '+', '.']);
    n.starts_with(|c: char| c.is_ascii_digit()) && (n.bytes().all(|c| c.is_ascii_digit() || b"._-+:eETZ".contains(&c)) || n.strip_prefix("0x").is_some_and(|h| h.bytes().all(|c| c.is_ascii_hexdigit())))
}

fn css(l: &Lang, p: &mut Pen) {
    let name = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-') || c >= 0x80;
    // Behind the colon of a declaration, and the brackets opened there.
    let (mut value, mut open) = (false, 0usize);
    while p.at < p.end {
        let c = p.byte(p.at);
        if p.long(l) {
        } else if l.line.iter().any(|s| p.on(s)) {
            p.ink(p.line(), Class::Comment);
        } else if l.quotes.contains(&c) {
            p.ink(p.quoted(true), Class::Text);
        } else if c.is_ascii_digit() || c == b'.' && p.byte(p.at + 1).is_ascii_digit() {
            let to = p.number();
            p.ink(to + (p.byte(to) == b'%') as usize, Class::Number);
        } else if name(c) || matches!(c, b'$' | b'@' | b'!') {
            let to = p.run(p.at + 1, name);
            if !value && declares(p, to) {
                p.ink(to, Class::Key);
                p.at = p.run(to, |c| c != b':') + 1;
                (value, open) = (true, 0);
            } else if matches!(c, b'@' | b'!') {
                p.ink(to, Class::Keyword);
            } else if p.t[p.at..to].eq_ignore_ascii_case("url") && p.byte(to) == b'(' && !matches!(p.byte(to + 1), b'"' | b'\'') {
                // An address without quotes: `//` in it is no comment.
                p.at = to + 1;
                p.ink(p.run(p.at, |c| c != b')' && c != b'\n'), Class::Text);
            } else {
                p.at = to;
            }
        } else if c == b'#' && value && p.byte(p.at + 1) != b'{' {
            p.ink(p.run(p.at + 1, |c| c.is_ascii_hexdigit()), Class::Number);
        } else {
            match c {
                b'(' => open += 1,
                // The end of `(min-width: 600px)`.
                b')' if open == 0 => value = false,
                b')' => open -= 1,
                b'{' | b'}' | b';' => value = false,
                _ => {}
            }
            p.at += 1;
        }
    }
}

/// `color: red`, not `a:hover {`: what follows the colon ends before a brace opens.
fn declares(p: &Pen, from: usize) -> bool {
    let i = p.run(from, |c| c.is_ascii_whitespace());
    if p.byte(i) != b':' || p.byte(i + 1) == b':' {
        return false;
    }
    let mut open = 0;
    for k in i + 1..p.end.min(i + 400) {
        match p.byte(k) {
            b'(' => open += 1,
            b')' if open == 0 => return true,
            b')' => open -= 1,
            b';' | b'}' => return true,
            b'{' if p.byte(k - 1) != b'#' => return false,
            _ => {}
        }
    }
    true
}

fn markup(p: &mut Pen, php: bool) {
    while let Some(n) = p.t[p.at..p.end].find('<') {
        p.at += n;
        if p.on("<!--") {
            p.ink(p.closing("-->", p.at + 4, false), Class::Comment);
        } else if p.on("<![CDATA[") {
            p.ink(p.closing("]]>", p.at + 9, false), Class::Text);
        } else if php && p.on("<?") {
            p.ink(p.run(p.at + 2, |c| c == b'=' || c.is_ascii_alphabetic()), Class::Key);
            let end = p.t[p.at..p.end].find("?>").map_or(p.end, |n| p.at + n);
            p.inside(end, |p| code(&PHP, p));
            p.ink(p.end.min(end + 2), Class::Key);
        } else if matches!(p.byte(p.at + 1), b'/' | b'!' | b'?' | b'_' | 0x80..) || p.byte(p.at + 1).is_ascii_alphabetic() {
            tag(p);
        } else {
            p.at += 1;
        }
    }
    p.at = p.end;
}

fn tag(p: &mut Pen) {
    let from = p.at + 1;
    p.ink(p.run(from + 1, |c| !c.is_ascii_whitespace() && !matches!(c, b'>' | b'/' | b'<' | b'"')), Class::Key);
    let name = p.t[from..p.at].to_ascii_lowercase();
    loop {
        match p.byte(p.at) {
            b'>' => break p.ink(p.at + 1, Class::Key),
            b'/' | b'?' if p.byte(p.at + 1) == b'>' => return p.ink(p.at + 2, Class::Key),
            q @ (b'"' | b'\'') => p.ink(p.closing(if q == b'"' { "\"" } else { "'" }, p.at + 1, false), Class::Text),
            // It was no tag, or it has no end.
            b'<' => return,
            _ if p.at >= p.end => return,
            _ => p.at += 1,
        }
    }
    if name != "script" && name != "style" {
        return;
    }
    let end = p.t[p.at..p.end].match_indices("</").map(|m| p.at + m.0).find(|i| p.t.get(i + 2..i + 2 + name.len()).is_some_and(|w| w.eq_ignore_ascii_case(&name))).unwrap_or(p.end);
    let nested = p.t[from..p.at].contains("scss") || p.t[from..p.at].contains("less");
    p.inside(end, |p| if name == "script" { code(&JS, p) } else { css(if nested { &SCSS } else { &CSS }, p) });
}

/// Unified and plain diffs. A hunk says how many lines it has: a removed line „-- x“ in it is not
/// the name of a file.
fn diff(p: &mut Pen) {
    let (mut old, mut new) = (0u32, 0u32);
    while p.at < p.end {
        let to = p.line();
        let l = &p.t[p.at..to];
        let outside = (old, new) == (0, 0);
        let class = match l.as_bytes().first() {
            Some(b'\\') => None,
            Some(b'@') if outside => {
                (old, new) = hunk(l).unwrap_or_default();
                Some(Class::Key)
            }
            _ if outside && ["diff ", "--- ", "+++ "].iter().any(|s| l.starts_with(s)) => Some(Class::Key),
            // Between the halves of a plain one, and above the signature of a mail.
            _ if outside && matches!(l.trim_end(), "---" | "--") => None,
            Some(b'+' | b'>') => {
                new = new.saturating_sub(1);
                Some(Class::Added)
            }
            Some(b'-' | b'<') => {
                old = old.saturating_sub(1);
                Some(Class::Removed)
            }
            _ => {
                (old, new) = (old.saturating_sub(1), new.saturating_sub(1));
                None
            }
        };
        if let Some(c) = class {
            p.ink(to, c);
        }
        p.at = (to + 1).min(p.end);
    }
}

/// How many lines of the old and of the new file: `@@ -3,7 +3,9 @@`.
fn hunk(l: &str) -> Option<(u32, u32)> {
    let mut parts = l.split(' ').skip(1);
    let mut count = |sign| {
        let r = parts.next()?.strip_prefix(sign)?;
        r.split_once(',').map_or(Some(1), |(_, n)| n.parse().ok())
    };
    Some((count('-')?, count('+')?))
}

#[cfg(test)]
mod tests {
    use super::Class::*;
    use super::*;

    /// The coloured parts, after a check that they lie in order, apart and on whole characters.
    fn parts<'a>(lang: &str, text: &'a str) -> Vec<(&'a str, Class)> {
        let mut at = 0;
        let out = spans(lang, text).into_iter().map(|(r, s)| {
            assert!(at <= r.start && r.start < r.end, "{lang}: {r:?} after {at} in {text:?}");
            at = r.end;
            let Style::Ink(c) = s else { panic!("{lang}: {s:?}") };
            (&text[r], c)
        });
        out.collect()
    }

    #[track_caller]
    fn is(lang: &str, text: &str, want: &[(&str, Class)]) {
        assert_eq!(parts(lang, text), want, "{lang}: {text}");
    }

    /// A paragraph goes on from the side it began at, also where a piece begins with a word of the
    /// other direction.
    #[test]
    fn all_pieces_of_a_paragraph_are_read_the_same_way() {
        let from_right = |text: &str, rtl| {
            let all: Vec<bool> = cut(Para { rtl, ..Para::new(Look::H1, text) }).iter().map(|p| if let Piece::Text(p) = p { p.from_right() } else { panic!("{p:?}") }).collect();
            assert!(all.len() > 2 && all.iter().all(|r| *r == all[0]), "{all:?}");
            all[0]
        };
        let (hebrew, czech) = ("שלום ".to_string() + &"Praha 12. ".repeat(WHOLE / 4), "Slovo ".to_string() + &"שלום ".repeat(WHOLE / 4));
        assert!(from_right(&hebrew, None) && from_right(&czech, Some(true)));
        assert!(!from_right(&czech, None) && !from_right(&hebrew, Some(false)));
    }

    #[test]
    fn code_has_its_colours() {
        is("rs", "fn a<'a>(c: char) -> u32 { 'x'; r#\"a\"b\"#; 0..10 } // č\n/* a\n */ let", &[("fn", Keyword), ("'x'", Text), ("r#\"a\"b\"#", Text), ("0", Number), ("10", Number), ("// č", Comment), ("/* a\n */", Comment), ("let", Keyword)]);
        is("cpp", "#include <a>\nint x = 0x1F'00; char c = '\\''; auto s = R\"(\"\n)\";", &[("#include", Keyword), ("int", Keyword), ("0x1F'00", Number), ("char", Keyword), ("'\\''", Text), ("auto", Keyword), ("R\"(\"\n)\"", Text)]);
        is("cs", "#region\nvar p = @\"C:\\\"; // x", &[("#region", Keyword), ("var", Keyword), ("@\"C:\\\"", Text), ("// x", Comment)]);
        is("java", "class A { int b = 1_000L; }", &[("class", Keyword), ("int", Keyword), ("1_000L", Number)]);
        is("kt", "val s = \"\"\"a\n\"b\"\"\"", &[("val", Keyword), ("\"\"\"a\n\"b\"\"\"", Text)]);
        is("go", "func f() { s := `a\nb` }", &[("func", Keyword), ("`a\nb`", Text)]);
        is("swift", "#if DEBUG\nlet a = 1.5e-3", &[("#if", Keyword), ("let", Keyword), ("1.5e-3", Number)]);
        is("dart", "final a = 'b';", &[("final", Keyword), ("'b'", Text)]);
        is("py", "def f(): # x\n  '''a\n'b' '''\n  return None", &[("def", Keyword), ("# x", Comment), ("'''a\n'b' '''", Text), ("return", Keyword), ("None", Keyword)]);
        is("rb", "=begin\nx\n=end\nend", &[("=begin\nx\n=end", Comment), ("end", Keyword)]);
        is("lua", "--[[ a\n]] local s = [[b\nc]] -- d", &[("--[[ a\n]]", Comment), ("local", Keyword), ("[[b\nc]]", Text), ("-- d", Comment)]);
        is("sql", "Select 'it''s' FROM a -- b", &[("Select", Keyword), ("'it'", Text), ("'s'", Text), ("FROM", Keyword), ("-- b", Comment)]);
    }

    #[test]
    fn shells_have_their_own_words() {
        is("sh", "#!/bin/sh\nif [ $# -gt 2 ]; then echo \"${#a[@]}\" ${#a} a#b; fi # c", &[("#!/bin/sh", Comment), ("if", Keyword), ("2", Number), ("then", Keyword), ("\"${#a[@]}\"", Text), ("fi", Keyword), ("# c", Comment)]);
        is("sh", "echo 'a\\' for-each", &[("'a\\'", Text)]);
        is("ps1", "<# a\n#> If ($true -EQ 'C:\\') { }", &[("<# a\n#>", Comment), ("If", Keyword), ("$true", Keyword), ("-EQ", Keyword), ("'C:\\'", Text)]);
        is("ps1", "$a = @\"\n\"b\"\n\"@", &[("@\"\n\"b\"\n\"@", Text)]);
        is("bat", "@echo off\n:: a\nREM b\nset X=\"C:\\\"", &[("echo", Keyword), ("off", Keyword), (":: a", Comment), ("REM b", Comment), ("set", Keyword), ("\"C:\\\"", Text)]);
    }

    #[test]
    fn a_slash_divides_or_begins_an_expression() {
        is("js", "a / b / c; x = /[/\"]+/g; return /'/", &[("/[/\"]+/g", Text), ("return", Keyword), ("/'/", Text)]);
        is("tsx", "const a = <p>x</p>; `a\n${b}`", &[("const", Keyword), ("`a\n${b}`", Text)]);
        is("js", "e.default; type = 1; ...of", &[("1", Number), ("of", Keyword)]);
    }

    #[test]
    fn data_has_keys() {
        is("json", "{\"a\":[1,true,\"b: c\"], \"d\" : null}", &[("\"a\"", Key), ("1", Number), ("true", Keyword), ("\"b: c\"", Text), ("\"d\"", Key), ("null", Keyword)]);
        is("jsonc", "// a\n{\"b\": /* c */ -1.5}", &[("// a", Comment), ("\"b\"", Key), ("/* c */", Comment), ("-1.5", Number)]);
        is("yaml", "a: b, c # d\n- e: 2026-12-24\n- 'f'\nurl: http://x#y\ng: {h: yes}", &[("a", Key), ("# d", Comment), ("e", Key), ("2026-12-24", Number), ("'f'", Text), ("url", Key), ("g", Key), ("h", Key), ("yes", Keyword)]);
        is("toml", "[a.b]\nc = \"d\"\ne = [\n  1, 'f',\n]\ng = '''h\ni'''", &[("[a.b]", Key), ("c", Key), ("\"d\"", Text), ("e", Key), ("1", Number), ("'f'", Text), ("g", Key), ("'''h\ni'''", Text)]);
        is("ini", "; a\n[b c]\r\nd=C:\\e\nf = 10", &[("; a", Comment), ("[b c]\r", Key), ("d", Key), ("f", Key), ("10", Number)]);
        is("reg", "[HKEY_CURRENT_USER\\A]\n\"b\"=\"C:\\\\d\"\n@=\"e\"", &[("[HKEY_CURRENT_USER\\A]", Key), ("\"b\"", Key), ("\"C:\\\\d\"", Text), ("@", Key), ("\"e\"", Text)]);
    }

    #[test]
    fn style_sheets_have_declarations() {
        is("css", "@media (min-width: 60px) {\n a:hover, b::after { color: #fff; margin: 0 1.5em !important }\n}", &[("@media", Keyword), ("min-width", Key), ("60px", Number), ("color", Key), ("#fff", Number), ("margin", Key), ("0", Number), ("1.5em", Number), ("!important", Keyword)]);
        is("css", "a{background:url(http://x/y) 50%;--c:\"d\"}", &[("background", Key), ("http://x/y", Text), ("50%", Number), ("--c", Key), ("\"d\"", Text)]);
        is("scss", "$a: 1px; // b\n&:hover { a { b: c } }", &[("$a", Key), ("1px", Number), ("// b", Comment), ("b", Key)]);
    }

    #[test]
    fn pages_have_scripts_and_styles() {
        is("html", "<!-- a --><p class=\"b\">it's 1 < 2</p><br/>", &[("<!-- a -->", Comment), ("<p", Key), ("\"b\"", Text), (">", Key), ("</p", Key), (">", Key), ("<br", Key), ("/>", Key)]);
        is("html", "<script>let a = '</p>'</SCRIPT><style>a{b:1}</style>", &[("<script", Key), (">", Key), ("let", Keyword), ("'</p>'", Text), ("</SCRIPT", Key), (">", Key), ("<style", Key), (">", Key), ("b", Key), ("1", Number), ("</style", Key), (">", Key)]);
        is("xml", "<?xml version=\"1.0\"?><a:b><![CDATA[<c>]]></a:b>", &[("<?xml", Key), ("\"1.0\"", Text), ("?>", Key), ("<a:b", Key), (">", Key), ("<![CDATA[<c>]]>", Text), ("</a:b", Key), (">", Key)]);
        is("php", "<b><?php echo 'a\nb'; # c\n?></b>", &[("<b", Key), (">", Key), ("<?php", Key), ("echo", Keyword), ("'a\nb'", Text), ("# c", Comment), ("?>", Key), ("</b", Key), (">", Key)]);
        is("php", "$a = NULL;", &[("NULL", Keyword)]);
    }

    /// A line is what the hunk says it is, whatever it begins with.
    #[test]
    fn a_diff_counts_its_lines() {
        let text = "diff --git a b\n--- a/x\n+++ b/x\n@@ -1,3 +1,3 @@ f\n a\n--- b\n+++ c\n-d\n+e\n\\ No newline\n--- a/y\n---\n";
        is("diff", text, &[("diff --git a b", Key), ("--- a/x", Key), ("+++ b/x", Key), ("@@ -1,3 +1,3 @@ f", Key), ("--- b", Removed), ("+++ c", Added), ("-d", Removed), ("+e", Added), ("--- a/y", Key)]);
        is("patch", "1c1\n< a\n---\n> b\n", &[("< a", Removed), ("> b", Added)]);
    }

    #[test]
    fn a_string_without_an_end_costs_its_line() {
        is("js", "a = 'b\nlet c", &[("'b", Text), ("let", Keyword)]);
        is("py", "s = \"a\\\nb\" if", &[("\"a\\\nb\"", Text), ("if", Keyword)]);
        is("json", "{\"a\n\"b\": 1", &[("\"a", Text), ("\"b\"", Key), ("1", Number)]);
        // One over more lines, and a comment, go to the end.
        is("go", "`a\nfunc", &[("`a\nfunc", Text)]);
        is("c", "/* a\nint", &[("/* a\nint", Comment)]);
    }

    /// Nothing in a file may bring the lexer down, whatever it is cut from.
    #[test]
    fn any_text_goes_through_any_language() {
        let bits = ["\\", "\"", "'", "`", "/", "/*", "*/", "#", "<", "<?", "?>", ">", "<script>", "</", "{", "}", "[", "]", "(", ")", ":", "=", ",", ";", "-", "--", "@", "@@ -1 +1 @@", "\n", "\r\n", " ", "ž", "😀", "0x", "1e", ".", "a", "\0", "'''", "url(", "$", "+"];
        let mut seed = 7u32;
        for lang in LANGS {
            for _ in 0..300 {
                let text: String = (0..12).map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    bits[(seed >> 16) as usize % bits.len()]
                }).collect();
                parts(lang.names[0], &text);
            }
        }
    }

    /// What is coloured does not depend on where the text is cut.
    #[test]
    fn a_comment_goes_on_over_pieces() {
        for text in [format!("let a;\n/*{}*/ let b;\n", " slovo č\n".repeat(2000)), format!("`{}` let b;", "x".repeat(9001)), "let a = 'b'; ".repeat(2000)] {
            let (mut at, mut seen) = (0, Vec::new());
            for p in pieces(Look::Mono, "js", &text) {
                let Piece::Text(p) = p else { panic!() };
                at += text[at..].find(&p.text).unwrap();
                seen.extend(p.spans.iter().flat_map(|(r, s)| (at + r.start..at + r.end).map(|i| (i, *s))));
                at += p.text.len();
            }
            // All but the line ends between the pieces, which are in none.
            let all = spans("js", &text).into_iter().flat_map(|(r, s)| r.map(move |i| (i, s)));
            assert!(all.filter(|(i, _)| text.as_bytes()[*i] != b'\n').eq(seen.into_iter().filter(|(i, _)| text.as_bytes()[*i] != b'\n')));
        }
    }

    /// The longest coloured file, as one line of JavaScript. Such a build of the tests needs
    /// CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true: `cargo test --release -p fm-app --bin fm -- --ignored --nocapture how_long`.
    #[test]
    #[ignore = "a measurement"]
    fn how_long_a_megabyte_takes() {
        for (lang, bit) in [("js", "function a(b,c){return b/c+\"d\"+/e/.test(b)?1:{f:c.g}}"), ("js", "a/b;"), ("js", "="), ("json", "{\"a\":[1,true,\"b\"],"), ("css", "a:hover{color:red}"), ("css", "a:"), ("html", "<p class=\"a\">b</p>"), ("html", "<"), ("html", "</"), ("yaml", "a #"), ("rs", "'"), ("diff", "-a\n")] {
            let text = bit.repeat((1 << 20) / bit.len());
            let t = std::time::Instant::now();
            let n = pieces(Look::Mono, lang, &text).len();
            println!("{lang} {bit}: {n} pieces, {:?}", t.elapsed());
        }
    }
}
