//! What a merge could not take along, in the user's words.

/// The sentence for a word in `Made::left`, about `n` files with the names `who`, when their reader would
/// miss it. The colours meant for print ("OutputIntents") are only a remark for a print shop: what is seen
/// and printed is the same.
pub fn note(word: &str, n: usize, who: &str) -> Option<String> {
    Some(match (word, n) {
        ("Sig", 1) => format!("Podpis v {who} po sloučení neplatí, originál zůstal."),
        ("Sig", _) => format!("Podpisy {n} souborů po sloučení neplatí, originály zůstaly: {who}."),
        ("EmbeddedFiles", 1) => format!("Přílohy souboru {who} se nepřenesly."),
        ("EmbeddedFiles", _) => format!("Přílohy {n} souborů se nepřenesly: {who}."),
        ("SubmitForm", 1) => format!("Tlačítka pro odeslání nebo vymazání formuláře v {who} po sloučení nefungují."),
        ("SubmitForm", _) => format!("Tlačítka pro odeslání nebo vymazání formuláře po sloučení nefungují u {n} souborů: {who}."),
        // Its form asked viewers to draw what is filled in, and some do not do it without being asked.
        ("NeedAppearances", 1) => format!("Vyplněné údaje v {who} se po sloučení v některých programech nemusí zobrazit."),
        ("NeedAppearances", _) => format!("Vyplněné údaje {n} souborů se po sloučení v některých programech nemusí zobrazit: {who}."),
        // The fields that scripts work out from others.
        ("CO", 1) => format!("Automatické výpočty ve formuláři {who} po sloučení nefungují."),
        ("CO", _) => format!("Automatické výpočty ve formulářích po sloučení nefungují u {n} souborů: {who}."),
        // The address that links without one of their own go on from.
        ("URI", 1) => format!("Některé webové odkazy v {who} po sloučení nemusí fungovat."),
        ("URI", _) => format!("Některé webové odkazy {n} souborů po sloučení nemusí fungovat: {who}."),
        ("Frames", 1) => format!("Soubor {who} má víc obrázků, v PDF je jen první."),
        ("Frames", _) => format!("Z {n} souborů s více obrázky je v PDF jen první obrázek: {who}."),
        _ => return None,
    })
}
