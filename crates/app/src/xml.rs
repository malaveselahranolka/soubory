//! Reads the XML parts of documents, one thing after another, by the names without their prefixes.
//! It is no checking parser: the text may end anywhere (a part is read only up to a limit), and
//! what makes no sense is passed over.
use std::borrow::Cow;

pub enum Event<'a> {
    /// An element begins. [`Xml::attr`] tells its attributes, `<a/>` closes at once.
    Open(&'a str),
    Close,
    Text(Cow<'a, str>),
}

pub struct Xml<'a> {
    rest: &'a str,
    /// The attributes of the element opened last, and the prefix of its name.
    tag: &'a str,
    pub prefix: &'a str,
    /// It was `<a/>`: its end comes next.
    empty: bool,
    depth: usize,
    /// Asked now and then whether to go on; the text ends when not.
    go: &'a dyn Fn() -> bool,
    count: u32,
}

impl<'a> Xml<'a> {
    pub fn new(text: &'a str, go: &'a dyn Fn() -> bool) -> Xml<'a> {
        Xml { rest: text, tag: "", prefix: "", empty: false, depth: 0, go, count: 0 }
    }

    /// How many elements are open. After an `Open` this is the element's own depth.
    pub fn depth(&self) -> usize {
        self.depth
    }

    /// The next thing inside the element whose depth is `depth`; None at its end.
    pub fn within(&mut self, depth: usize) -> Option<Event<'a>> {
        self.next().filter(|_| self.depth >= depth)
    }

    /// Passes over the element that was just opened.
    pub fn skip(&mut self) {
        let depth = self.depth;
        while self.within(depth).is_some() {}
    }

    pub fn next(&mut self) -> Option<Event<'a>> {
        loop {
            let e = self.step()?;
            // The same thing once more, for programs that do not know the form before it. Passed
            // over here and not by `skip`: there may be one in the other, any number of them.
            if !matches!(e, Event::Open("Fallback")) {
                return Some(e);
            }
            let depth = self.depth;
            while self.step().is_some() && self.depth >= depth {}
        }
    }

    fn step(&mut self) -> Option<Event<'a>> {
        if std::mem::take(&mut self.empty) {
            self.depth -= 1;
            return Some(Event::Close);
        }
        self.count += 1;
        if self.count % 64 == 0 && !(self.go)() {
            self.rest = "";
        }
        loop {
            let Some(tag) = self.rest.strip_prefix('<') else {
                let text;
                (text, self.rest) = self.rest.split_at(self.rest.find('<').unwrap_or(self.rest.len()));
                if text.is_empty() {
                    return None;
                }
                return Some(Event::Text(plain(text)));
            };
            if let Some(t) = tag.strip_prefix("![CDATA[") {
                let (text, rest) = t.split_once("]]>").unwrap_or((t, ""));
                self.rest = rest;
                return Some(Event::Text(Cow::Borrowed(text)));
            }
            if tag.starts_with(['!', '?']) {
                let end = if tag.starts_with("!--") { "-->" } else { ">" };
                self.rest = tag.split_once(end).map_or("", |t| t.1);
                continue;
            }
            // A „>“ may stand inside an attribute.
            let mut quote = 0;
            let end = tag.bytes().position(|b| {
                match b {
                    b'"' | b'\'' if quote == 0 => quote = b,
                    _ if quote == b => quote = 0,
                    _ => {}
                }
                b == b'>' && quote == 0
            });
            // Cut off within it.
            let Some(end) = end else {
                self.rest = "";
                return None;
            };
            self.rest = &tag[end + 1..];
            let tag = &tag[..end];
            if tag.starts_with('/') {
                self.depth = self.depth.saturating_sub(1);
                return Some(Event::Close);
            }
            let open = tag.strip_suffix('/').unwrap_or(tag);
            self.empty = open.len() < tag.len();
            let (whole, attrs) = open.split_at(open.find(|c: char| c.is_ascii_whitespace()).unwrap_or(open.len()));
            self.tag = attrs;
            self.depth += 1;
            let name;
            (self.prefix, name) = local(whole);
            return Some(Event::Open(name));
        }
    }

    /// An attribute of the element opened last, by its name without the prefix.
    pub fn attr(&self, name: &str) -> Option<String> {
        self.attrs().find(|(n, _)| local(n).1 == name).map(|(_, v)| plain(v).into_owned())
    }

    /// The attribute `r:id`, which names a relationship; there may be an `id` beside it.
    pub fn rel(&self) -> Option<String> {
        self.attrs().find(|(n, _)| matches!(local(n), (p, "id") if !p.is_empty())).map(|(_, v)| plain(v).into_owned())
    }

    /// The attribute as a number.
    pub fn num<T: std::str::FromStr>(&self, name: &str) -> Option<T> {
        self.attr(name)?.trim().parse().ok()
    }

    /// A switch: there without a value it is on.
    pub fn on(&self, name: &str) -> bool {
        !matches!(self.attr(name).as_deref(), Some("0" | "false" | "off" | "none"))
    }

    fn attrs(&self) -> impl Iterator<Item = (&'a str, &'a str)> + use<'a> {
        let mut rest = self.tag;
        std::iter::from_fn(move || {
            let (name, value) = rest.split_once('=')?;
            let value = value.trim_start();
            let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
            let (value, after) = value[1..].split_once(quote)?;
            rest = after;
            Some((name.trim(), value))
        })
    }
}

/// Prefix and name.
fn local(name: &str) -> (&str, &str) {
    name.split_once(':').unwrap_or(("", name))
}

fn plain(s: &str) -> Cow<'_, str> {
    if !s.contains('&') {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    crate::contents::unescape(s, &mut out);
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(s: &str) -> String {
        let mut x = Xml::new(s, &|| true);
        let mut out = String::new();
        while let Some(e) = x.next() {
            match e {
                Event::Open(n) => out += &format!("<{n}{}>", x.attrs().map(|(n, v)| format!(" {n}={v}")).collect::<String>()),
                Event::Close => out += "</>",
                Event::Text(t) => out += &t,
            }
        }
        out + &format!("|{}", x.depth())
    }

    #[test]
    fn elements_texts_and_attributes() {
        assert_eq!(all("\u{feff}<?xml version=\"1.0\"?>\r\n<!-- <x> --><w:p a='1' w:b = \"2 > 1\"><w:t xml:space=\"preserve\"> a &lt; &#x17E; </w:t><w:br/><![CDATA[<&amp;>]]></w:p>"), "\u{feff}\r\n<p a=1 w:b=2 > 1><t xml:space=preserve> a < ž </><br></><&amp;></>|0");
        assert_eq!(all("<a><mc:Choice>1</mc:Choice><mc:Fallback><b><c/></b>2</mc:Fallback>3</a>"), "<a><Choice>1</>3</>|0");
        // Cut off anywhere, or nonsense: it ends.
        assert_eq!(all("<a><b x=\"1"), "<a>|1");
        assert_eq!(all("<a>te"), "<a>te|1");
        assert_eq!(all("</a></a><b x y=2 z>t"), "</></><b>t|1");
        assert_eq!(all("<<>><//><"), "<<>></>|0");
        assert_eq!(all("<!DOCTYPE x"), "|0");
    }

    /// Each one in another: not a call in a call, on a stack smaller than any thread's here.
    #[test]
    fn what_is_there_twice_may_be_as_deep_as_it_wants() {
        let run = || {
            let deep = 500_000;
            assert_eq!(all(&("<a>".to_string() + &"<mc:Fallback>".repeat(deep) + "<b/>")), format!("<a>|{}", deep + 1));
            assert_eq!(all(&("<a>".to_string() + &"<mc:Fallback>".repeat(deep) + "<b/>" + &"</mc:Fallback>".repeat(deep) + "<mc:Fallback/><c/></a>")), "<a><c></></>|0");
        };
        std::thread::Builder::new().stack_size(256 << 10).spawn(run).unwrap().join().unwrap();
    }

    #[test]
    fn walking_in_and_over() {
        let mut x = Xml::new("<a><s id=\"5\" r:id=\"rId1\" on=\"0\"><t>1</t></s><t>2</t></a><t>3</t>", &|| true);
        assert!(matches!(x.next(), Some(Event::Open("a"))));
        let a = x.depth();
        assert!(matches!(x.within(a), Some(Event::Open("s"))));
        assert_eq!((x.num("id"), x.rel().as_deref(), x.on("on"), x.on("off")), (Some(5), Some("rId1"), false, true));
        x.skip();
        assert!(matches!(x.within(a), Some(Event::Open("t"))));
        assert!(matches!(x.within(a), Some(Event::Text(t)) if t == "2"));
        assert!(matches!(x.within(a), Some(Event::Close)));
        assert!(x.within(a).is_none());
        assert!(matches!(x.next(), Some(Event::Open("t"))), "after a's end it goes on");
        // Nobody waits any more.
        let long = "<a>x</a>".repeat(1000);
        let mut x = Xml::new(&long, &|| false);
        let mut n = 0;
        while x.next().is_some() {
            n += 1;
        }
        assert_eq!(n, 63);
    }
}
