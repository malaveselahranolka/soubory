//! Small PDFs that the tests write themselves, here and in tests/pdf.rs.

/// Pages of a width, a height (points) and what is drawn on them; `more` goes to the trailer.
pub fn pdf(pages: &[(u32, u32, &str)], more: &str) -> Vec<u8> {
    let kids: Vec<_> = (0..pages.len()).map(|i| format!("{} 0 R", 3 + 2 * i)).collect();
    let mut objects = vec!["<</Type/Catalog/Pages 2 0 R>>".into(), format!("<</Type/Pages/Count {}/Kids[{}]>>", pages.len(), kids.join(" "))];
    for (i, (w, h, draw)) in pages.iter().enumerate() {
        objects.push(format!("<</Type/Page/Parent 2 0 R/MediaBox[0 0 {w} {h}]/Contents {} 0 R/Resources<<>>>>", 4 + 2 * i));
        objects.push(format!("<</Length {}>>stream\n{draw}\nendstream", draw.len()));
    }
    let (mut b, mut at) = (b"%PDF-1.7\n".to_vec(), Vec::new());
    for (i, o) in objects.iter().enumerate() {
        at.push(b.len());
        b.extend(format!("{} 0 obj\n{o}\nendobj\n", i + 1).bytes());
    }
    let xref = b.len();
    b.extend(format!("xref\n0 {}\n0000000000 65535 f \n", at.len() + 1).bytes());
    b.extend(at.iter().flat_map(|a| format!("{a:010} 00000 n \n").into_bytes()));
    b.extend(format!("trailer\n<</Size {}/Root 1 0 R{more}>>\nstartxref\n{xref}\n%%EOF\n", at.len() + 1).bytes());
    b
}

/// A black square in the lower left quarter.
pub const QUARTER: &str = "0 0 100 100 re f";

/// So many curves that drawing them takes seconds.
pub fn slow() -> String {
    let mut x = 1u32;
    let mut n = || {
        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        20 + (x >> 16) % 560
    };
    (0..400_000).map(|_| format!("{} {} m {} {} {} {} {} {} c S\n", n(), n(), n(), n(), n(), n(), n(), n())).collect()
}
