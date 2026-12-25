//! What a merge could not take along, in the user's words.

/// The sentence for a word in `Made::left`, when the reader of the file would miss it. The colours meant
/// for print ("OutputIntents") are only a remark for a print shop: what is seen and printed is the same.
pub fn note(word: &str, file: &str) -> Option<String> {
    Some(match word {
        "Sig" => format!("Podpis v „{file}“ po sloučení neplatí, originál zůstal."),
        "EmbeddedFiles" => format!("Přílohy souboru „{file}“ se nepřenesly."),
        "SubmitForm" => format!("Tlačítka pro odeslání nebo vymazání formuláře v „{file}“ po sloučení nefungují."),
        // Its form asked viewers to draw what is filled in, and some do not do it without being asked.
        "NeedAppearances" => format!("Vyplněné údaje v „{file}“ se po sloučení v některých programech nemusí zobrazit."),
        // The fields that scripts work out from others.
        "CO" => format!("Automatické výpočty ve formuláři „{file}“ po sloučení nefungují."),
        // The address that links without one of their own go on from.
        "URI" => format!("Některé webové odkazy v „{file}“ po sloučení nemusí fungovat."),
        "Frames" => format!("Soubor „{file}“ má víc obrázků, v PDF je jen první."),
        _ => return None,
    })
}
