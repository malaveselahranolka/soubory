//! The forms of all files side by side: each below a field of its own, their fonts all in one place.
use super::*;

/// A font as it stands in the new form, the [`Pdf::print`] of what makes it another one, and whether
/// viewers have it. Without a text a field names it and its form does not have it.
pub(super) type Font = (Vec<u8>, u64, bool);

impl<W: Write> Doc<W> {
    /// Copies the form of a document. What its fields are drawn like is known only after its pages.
    pub(super) fn add_form(&mut self, pdf: &mut Pdf, form: &[u8]) -> Res<()> {
        // Two copies of one form would share what is filled in: each gets a field above its own.
        let (above, mut kids, fields) = ((4 + self.files + self.file) as u32, Vec::new(), pdf.find(form, "Fields")?);
        let parent = format!("/Parent {above} 0 R").into_bytes();
        // Also when it lists no fields: there may be some on the pages.
        let fonts = pdf.find(form, "DR").and_then(|r| pdf.find(&r, "Font"))?;
        for (k, v) in dict(&fonts) {
            // Fonts that every viewer has are known by their names, which is worth more than how they
            // are coded, but not when that gives them other letters.
            let font = pdf.real(v)?;
            let (base, coded) = (get(&font, "BaseFont"), pdf.find(&font, "Encoding")?);
            let known = get(&font, "Subtype") == b"/Type1" && get(&font, "FontDescriptor").is_empty();
            let print = match (known, get(&coded, "Differences")) {
                (true, b"") => pdf.print(base)?,
                (true, _) => pdf.print(&[base, b" ", &coded].concat())?,
                _ => pdf.print(v)?,
            };
            self.call(pdf, k, v, print, known)?;
        }
        for key in ["DA", "Q"] {
            let v = get(form, key);
            let v = if key == "DA" && !v.is_empty() { self.styled(pdf, v)? } else { self.value(v, false) };
            self.for_all.extend((!v.is_empty()).then(|| (key, [b"/", key.as_bytes(), &v].concat())));
        }
        for f in array(&fields) {
            let (mut top, mut up) = (Vec::new(), f.to_vec());
            // Some lists name what lies below another field too, whose words count for it.
            for _ in 0..DEPTH_MAX {
                let o = pdf.real(&up)?;
                if !o.starts_with(b"<<") || get(&o, "Type").starts_with(b"/Page") {
                    break;
                }
                (top, up) = (up, get(&o, "Parent").to_vec());
            }
            match reference(&top) {
                Some(n) if self.more.insert(n, parent.clone()).is_some() => {}
                _ => kids.extend(self.whole(pdf, &top, &parent, true)?),
            }
        }
        if !kids.is_empty() {
            let more = [format!("/XFA null/SigFlags null/CO null/DR null/NeedAppearances null/Fields null/T({above})/Kids[").as_bytes(), &kids, b"]"].concat();
            let t = self.entries(pdf, form, &more, true)?;
            self.put(above, &[&t])?;
            self.forms += &format!("{above} 0 R ");
        }
        // Which fields are worked out from others, by scripts.
        self.left.extend((!array(&pdf.find(form, "CO")?).is_empty()).then_some((self.file, "CO")));
        Ok(())
    }

    /// Gives a font of the form a name that no other font has: its own or that and a number. One that
    /// only a field names (`v` is empty) is what the viewer takes for it, by its name. So it may be one
    /// that every viewer has (`known`), but none that another file brings along.
    fn call(&mut self, pdf: &mut Pdf, key: &[u8], v: &[u8], print: u64, known: bool) -> Res<()> {
        pdf.burn((100 + key.len()) * self.fonts.len())?;
        let ends = (1..).map(|n| if n == 1 { String::new() } else { format!("-{n}") });
        let fits = |f: &Font| f.1 == print || known && f.2 && (v.is_empty() || f.0.is_empty());
        let (new, end) = ends.map(|end| (name(&[key, end.as_bytes()].concat()), end)).find(|n| self.fonts.get(&n.0).is_none_or(fits)).unwrap_or_default();
        if self.fonts.get(&new).is_none_or(|f| f.0.is_empty()) {
            let text = if v.is_empty() { Vec::new() } else { [key, end.as_bytes(), &self.value(v, false)].concat() };
            self.fonts.insert(new, (text, print, known));
        }
        self.called.insert(name(key), end);
        Ok(())
    }

    /// How a field is written (its DA), with what its fonts are called now.
    pub(super) fn styled(&mut self, pdf: &mut Pdf, raw: &[u8]) -> Res<Vec<u8>> {
        let text = meant(&pdf.real(raw)?);
        let (mut new, mut other, mut l) = (Vec::new(), false, Lex(&text, 0));
        while let t @ [first, ..] = l.token() {
            new.extend(t);
            if *first == b'/' {
                if !self.called.contains_key(&name(t)) {
                    self.call(pdf, t, b"", 0, true)?;
                }
                let end = &self.called[&name(t)];
                new.extend(end.bytes());
                other |= !end.is_empty();
            }
            new.push(b' ');
        }
        if !other {
            return Ok(self.value(raw, false));
        }
        // Many fields may name one long text, which becomes several times as long in each of them.
        pdf.burn(4 * new.len())?;
        Ok(format!("<{}>", new.iter().map(|b| format!("{b:02X}")).collect::<String>()).into())
    }
}
