//! What an operation is doing, in words: pure, from its state.
use super::*;

const NB: char = '\u{a0}';

/// "1 položka", "3 položky", "1 240 položek".
pub(super) fn count(n: u64) -> String {
    let t = crate::search::thousands(n as usize);
    match n {
        1 => format!("1{NB}položka"),
        2..=4 => format!("{t}{NB}položky"),
        _ => format!("{t}{NB}položek"),
    }
}

/// "240 z 5 000 položek".
pub(super) fn part_of(a: u64, all: u64) -> String {
    let t = |n| crate::search::thousands(n as usize);
    format!("{} z{NB}{}{NB}{}", t(a), t(all), if all == 1 { "položky" } else { "položek" })
}

/// "850 MB", "12,4 GB": shorter than a listing says it, and no wider while it grows.
pub(super) fn size(n: u64) -> String {
    let (unit, by) = match n {
        ..1024 => return fsys::format_size(n),
        ..0x10_0000 => ("kB", 10),
        ..0x4000_0000 => ("MB", 20),
        ..0x100_0000_0000 => ("GB", 30),
        _ => ("TB", 40),
    };
    let v = n as f64 / (1u64 << by) as f64;
    let digits = (by >= 30 || v < 10.0) as usize;
    fsys::decimal(format!("{v:.digits$}{NB}{unit}"))
}

/// As a person would round it; None for a few seconds.
fn span(d: Duration) -> Option<String> {
    let s = d.as_secs_f64();
    Some(match s {
        s if s < 10.0 => return None,
        s if s < 55.0 => format!("{}{NB}s", (s / 10.0).round() as u64 * 10),
        s if s < 3570.0 => format!("{}{NB}min", (s / 60.0).round() as u64),
        s => {
            let m = (s / 600.0).round() as u64 * 10;
            if m % 60 == 0 { format!("{}{NB}h", m / 60) } else { format!("{}{NB}h {}{NB}min", m / 60, m % 60) }
        }
    })
}

pub(super) fn left(d: Duration) -> String {
    span(d).map_or("zbývá několik sekund".into(), |t| format!("zbývá asi {t}"))
}

/// "kopírování" and "přesun": what a drive is in use by.
fn work_of(kind: Option<Kind>) -> &'static str {
    match kind {
        Some(Kind::Copy) => "kopírování",
        Some(Kind::Move) => "přesun",
        Some(Kind::Recycle) => "přesun do koše",
        Some(Kind::Delete) => "odstraňování",
        _ => "práce se soubory",
    }
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

impl State {
    /// How much is done, 0 to 1; None while that is not known. In steps that a bar can show.
    fn part(&self) -> Option<f32> {
        (self.phase == Phase::Running && self.points.1 > 0).then(|| (self.points.0 as f64 / self.points.1 as f64 * 400.0).min(400.0).floor() as f32 / 400.0)
    }

    pub(super) fn brief(&self) -> Brief {
        Brief { now: self.now(), part: self.part(), left: self.left(), stands: self.stands() }
    }

    fn by_items(&self) -> bool {
        matches!(self.plan.kind, Some(Kind::Delete | Kind::Recycle)) || self.bytes.1 == 0
    }

    /// What has said nothing for so long that the user should know, the disk or the server.
    pub(super) fn stands(&self) -> Option<&'static str> {
        let silent = matches!(self.now(), Now::Running | Now::Preparing | Now::Cancelling) && self.heard.is_some_and(|h| h.elapsed() >= Duration::from_secs(10));
        silent.then_some(if self.server { "server" } else { "disk" })
    }

    fn left(&self) -> Option<Duration> {
        (self.now() == Now::Running && self.stands().is_none()).then(|| self.clock.left(self.points.1)).flatten()
    }

    pub(super) fn detail(&self) -> String {
        let done = || {
            if self.own.is_some() && self.bytes.1 == 0 {
                format!("{} z{NB}{}", self.items.0, self.items.1)
            } else if self.by_items() { part_of(self.items.0, self.items.1) } else { format!("{} z{NB}{}", size(self.bytes.0), size(self.bytes.1)) }
        };
        if let Some(it) = self.stands() {
            return if self.cancel { format!("Ruší se, čeká se na {it}") } else { format!("{} zatím neodpovídá", capital(it)) };
        }
        match self.now() {
            Now::Asking => "Čeká na vaši odpověď".into(),
            Now::Cancelling => "Ruší se…".into(),
            Now::Windows => "Pokračuje v okně systému Windows".into(),
            Now::Waiting => {
                let (what, bytes) = self.waits.clone().unwrap_or_default();
                format!("Čeká, až doběhne {what}{}", if bytes > 0 { format!(" ({})", size(bytes)) } else { String::new() })
            }
            Now::Paused if self.phase == Phase::Running => format!("Pozastaveno, {}", done()),
            Now::Paused => "Pozastaveno".into(),
            Now::Preparing if self.items.1 == 0 => "Připravuje se".into(),
            Now::Preparing if self.by_items() => format!("Připravuje se, zatím {}", count(self.items.1)),
            Now::Preparing => format!("Připravuje se, zatím {} ({})", count(self.items.1), size(self.bytes.1)),
            Now::Running => {
                let mut v = vec![done()];
                v.extend(self.own.as_ref().map(|o| o.1.clone()).filter(|n| !n.is_empty()));
                if !self.by_items() {
                    v.extend(self.clock.speed().filter(|s| *s > 0).map(|s| format!("{}/s", size(s))));
                    v.extend(self.left().map(left));
                }
                v.join(", ")
            }
        }
    }
}

/// What counts of an operation when several are put together.
#[derive(Clone, Copy)]
pub(super) struct Brief {
    pub now: Now,
    pub part: Option<f32>,
    pub left: Option<Duration>,
    pub stands: Option<&'static str>,
}

/// Whole per cent of a `State::part`, never more than is done.
pub fn percent(part: f32) -> u32 {
    (part * 100.0 + 0.01) as u32
}

/// What the strip in the bottom bar says of all operations together.
#[derive(Clone, PartialEq, Debug)]
pub struct Strip {
    pub text: String,
    /// For a narrow bar.
    pub short: String,
    pub part: Option<f32>,
    pub now: Now,
}

pub(super) fn strip_of(ops: &[Brief]) -> Option<Strip> {
    // The first of these that any of them does is said.
    const ORDER: [Now; 7] = [Now::Asking, Now::Running, Now::Preparing, Now::Cancelling, Now::Windows, Now::Paused, Now::Waiting];
    let now = ORDER.into_iter().find(|n| ops.iter().any(|o| o.now == *n))?;
    let n = ops.len();
    let part = ops.iter().any(|o| o.part.is_some()).then(|| ops.iter().filter_map(|o| o.part).sum::<f32>() / n as f32);
    let percent = part.map(|p| format!("{}{NB}%", percent(p)));
    let (text, short) = match now {
        Now::Asking => ("Čeká na odpověď", "Dotaz"),
        Now::Paused => ("Pozastaveno", "Pauza"),
        Now::Waiting => ("Čeká ve frontě", "Čeká"),
        Now::Cancelling => ("Ruší se…", "Ruší se"),
        Now::Windows => ("V okně systému Windows", "Windows"),
        Now::Running | Now::Preparing => ("Připravuje se", "0\u{a0}%"),
    };
    // None of those that are at work goes on.
    let work = ops.iter().filter(|o| matches!(o.now, Now::Running | Now::Preparing | Now::Cancelling | Now::Windows));
    let stands = work.map(|o| o.stands).reduce(Option::and).flatten().filter(|_| now != Now::Asking);
    let (text, short) = match (percent, now) {
        (_, Now::Cancelling) if let Some(it) = stands => (format!("Ruší se, čeká se na {it}"), short.into()),
        (p, _) if let Some(it) = stands => (p.map_or(format!("Čeká se na {it}"), |p| format!("{p}, čeká se na {it}")), "Stojí".into()),
        (Some(p), Now::Running) if n > 1 => (format!("{p}, {n}{NB}{}", if n < 5 { "operace" } else { "operací" }), p),
        (Some(p), Now::Running) => (ops[0].left.map_or(p.clone(), |l| format!("{p}, {}", left(l))), p),
        _ => (text.into(), short.into()),
    };
    Some(Strip { text, short, part, now })
}

/// What a button of the panel does.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Do {
    Pause,
    Resume,
    /// Out of the queue.
    Start,
    /// The question comes to the front.
    Show,
    Cancel,
}

impl Do {
    pub fn label(self) -> &'static str {
        match self {
            Do::Pause => "Pozastavit",
            Do::Resume => "Pokračovat",
            Do::Start => "Spustit hned",
            Do::Show => "Zobrazit dotaz",
            Do::Cancel => "Zrušit",
        }
    }
}

/// An operation in the panel.
#[derive(Clone, PartialEq, Debug)]
pub struct Row {
    pub id: u64,
    pub title: String,
    pub place: String,
    pub part: Option<f32>,
    pub detail: String,
    pub now: Now,
    /// What it waits for: a disk or a server that says nothing.
    pub stands: Option<&'static str>,
    pub buttons: Vec<Do>,
}

pub(super) fn title(what: &str, back: Option<bool>) -> String {
    match back {
        Some(true) => format!("Vrácení zpět: {what}"),
        Some(false) => format!("Opakování: {what}"),
        None => capital(what),
    }
}

pub(super) fn row(op: &Op, s: &State) -> Row {
    let now = s.now();
    let buttons = match now {
        Now::Cancelling | Now::Windows => vec![],
        Now::Asking => vec![Do::Show, Do::Cancel],
        Now::Waiting => vec![Do::Start, Do::Cancel],
        Now::Paused => vec![Do::Resume, Do::Cancel],
        _ if s.held => vec![Do::Cancel],
        _ => vec![Do::Pause, Do::Cancel],
    };
    Row { id: op.id, title: s.own.as_ref().map_or_else(|| title(&op.what, op.back), |o| o.0.clone()), place: s.place.clone().unwrap_or_default(), part: s.part(), detail: s.detail(), now, stands: s.stands(), buttons }
}

/// What a screen reader says of an operation that was `old` a moment ago.
pub(super) fn said(old: Option<&Row>, new: &Row) -> Option<String> {
    let was = old.map(|r| r.now);
    let stood = old.is_some_and(|r| r.stands.is_some());
    let state = match new.now {
        now if was == Some(now) && stood == new.stands.is_some() => return None,
        Now::Cancelling if let Some(it) = new.stands => return Some(format!("{}: ruší se, čeká se na {it}", new.title)),
        // Its note comes in a moment.
        Now::Cancelling => return None,
        _ if let Some(it) = new.stands.filter(|_| !stood) => return Some(format!("{}: čeká se na {it}", new.title)),
        Now::Asking => "čeká na odpověď",
        Now::Paused => "pozastaveno",
        Now::Waiting => "čeká ve frontě",
        Now::Windows => "pokračuje v okně systému Windows",
        Now::Preparing | Now::Running => match was {
            None => "spuštěno",
            // From one phase to the other.
            Some(Now::Preparing | Now::Running) if stood == new.stands.is_some() => return None,
            _ => "pokračuje",
        },
    };
    Some(format!("{}: {state}", new.title))
}

// ---- notes and refusals ------------------------------------------------------------------------------

/// The note once it was cancelled in fm. `done`: something of it stays done; `nuked`: something of
/// it is gone for good.
pub(super) fn cancelled_note(what: &str, kind: Option<Kind>, done: bool, nuked: bool) -> String {
    match kind {
        _ if nuked && done => format!("Zrušeno: {what}. Co je v koši, vrátíte Ctrl+Z, trvale odstraněné vrátit nejde."),
        _ if nuked => "Zrušeno. Co už bylo odstraněno, vrátit nejde.".into(),
        Some(Kind::Recycle) if done => format!("Zrušeno: {what}. Co už je v koši, vrátíte Ctrl+Z."),
        _ if done => format!("Zrušeno: {what}. Hotové položky zůstaly, vrátíte je Ctrl+Z."),
        _ => format!("Zrušeno: {what}."),
    }
}

/// fm's own work was cancelled: "Zastaveno. Hotovo 12 z 40."
pub(super) fn stopped_note((done, all): (u64, u64)) -> String {
    match all {
        0 => "Zastaveno.".into(),
        _ => format!("Zastaveno. Hotovo {done} z {all}."),
    }
}

/// The note when it was cancelled in the middle of a file that was replacing another
/// (`Report::torn`), or failed there. `done`: something else was finished, which is said where it
/// still fits.
pub(super) fn torn_note(torn: &[PathBuf], cancelled: bool, done: bool) -> String {
    if !cancelled {
        return match torn {
            [p] => format!("„{}“ v cíli chybí, nepodařilo se ho nahradit.", crate::shell::ops::name(p)),
            v => format!("V cíli chybí {} {}, nepodařilo se je nahradit.", v.len(), if v.len() < 5 { "soubory" } else { "souborů" }),
        };
    }
    let gone = match torn {
        [p] => format!("Zrušeno. „{}“ v cíli chybí, nestihl se nahradit.", crate::shell::ops::name(p)),
        v if v.len() < 5 => format!("Zrušeno. V cíli chybí {} soubory, nestihly se nahradit.", v.len()),
        v => format!("Zrušeno. V cíli chybí {} souborů, nestihlo se nahradit.", v.len()),
    };
    let both = format!("{gone} Hotové položky zůstaly, vrátíte je Ctrl+Z.");
    // Two lines of the note.
    if done && both.chars().count() <= 150 { both } else { gone }
}

/// The same for what is there but written over in part (`Report::half`).
pub(super) fn half_note(files: &[(PathBuf, (u64, u64))]) -> String {
    match files {
        [(p, _)] => format!("„{}“ v cíli je přepsaný jen zčásti.", crate::shell::ops::name(p)),
        v if v.len() < 5 => format!("V cíli jsou {} soubory přepsané jen zčásti.", v.len()),
        v => format!("V cíli je {} souborů přepsaných jen zčásti.", v.len()),
    }
}

/// Ctrl+Z while `what` runs.
pub(super) fn no_undo(what: &str, paused: bool) -> String {
    match paused {
        true => format!("Nejdřív dokončete nebo zrušte {} {what}.", if what.starts_with("přesun") { "pozastavený" } else { "pozastavené" }),
        false => format!("Nejdřív počkejte, až doběhne {what}."),
    }
}

pub(super) fn in_use(kind: Option<Kind>) -> String {
    let (work, it) = (work_of(kind), if matches!(kind, None | Some(Kind::Rename | Kind::NewDir)) { "ji" } else { "ho" });
    format!("Na této jednotce ještě probíhá {work}. Nejdřív {it} dokončete, nebo zrušte.")
}

/// Why Windows should not shut down now.
pub(super) fn holds(what: &str, s: &State) -> String {
    match (s.now(), s.left()) {
        (Now::Paused, _) => format!("Pozastaveno: {what}."),
        (_, Some(l)) => format!("Probíhá {what}, dokončí se {}.", span(l).map_or("za několik sekund".into(), |t| format!("asi za {t}"))),
        _ => format!("Probíhá {what}."),
    }
}
