//! Quick Look for screen readers: the window's name says the file, its place, its status and what
//! is wrong with it; below it are the content as a document that can be read and scrolled, the
//! links in view and every control. What a part tells of itself is the same in the preview pane
//! ([`crate::uia`]).
//!
//! As there, a provider keeps only what it stands for and finds it again on every call, and
//! anything that changes state is posted to the window. A call that comes while the state is away
//! (`with_ql`) hears „not available“.
#![allow(non_upper_case_globals)]
use super::*;
use crate::scroll::Bar as ScrollBar;
use crate::uia::{OPTIONS, gone, int_array, none, not_now, screen_rect, scrolled};
use windows::Win32::{
    Graphics::Gdi::ScreenToClient,
    System::{Com::SAFEARRAY, Variant::VARIANT},
    UI::Accessibility::*,
};
use windows_core::{BSTR, Error, IUnknown, Result, implement};

// ---- a part, in either window -----------------------------------------------------------------------

/// The bar that scrolls the content up and down, or sideways.
pub fn bar_for(v: &Preview, p: Part, vertical: bool) -> Option<ScrollBar> {
    v.bars().into_iter().find(|b| p == Part::Doc && b.vertical == vertical)
}

/// What a part has to read apart from its name: the text of the content from the first line in view
/// on, the address of a link, what a slider stands at.
pub fn text(v: &Preview, p: Part) -> Option<String> {
    match (p, v.value(p)) {
        (Part::Doc, _) => Some(v.flow.words(64 << 10)),
        (Part::Link(n), _) => v.flow.link(n).map(str::to_string),
        (_, Value::Range { text, .. }) => Some(text),
        _ => None,
    }
}

pub fn has(v: &Preview, p: Part, pattern: UIA_PATTERN_ID) -> bool {
    match pattern {
        UIA_InvokePatternId => p != Part::Doc && v.value(p) == Value::Button,
        UIA_TogglePatternId => matches!(v.value(p), Value::Toggle(_)),
        UIA_RangeValuePatternId => matches!(v.value(p), Value::Range { .. }),
        UIA_ValuePatternId => matches!(p, Part::Doc | Part::Link(_)) || matches!(v.value(p), Value::Range { .. }),
        UIA_ScrollPatternId => bar_for(v, p, true).or(bar_for(v, p, false)).is_some(),
        _ => false,
    }
}

pub fn property(v: &Preview, p: Part, id: UIA_PROPERTY_ID) -> VARIANT {
    match id {
        UIA_ProviderDescriptionPropertyId => VARIANT::from("fm"),
        UIA_ProcessIdPropertyId => VARIANT::from(std::process::id() as i32),
        UIA_IsEnabledPropertyId => VARIANT::from(true),
        UIA_NamePropertyId => VARIANT::from(v.label(p).0.as_str()),
        UIA_AcceleratorKeyPropertyId => VARIANT::from(v.shortcut(p)),
        UIA_ControlTypePropertyId => VARIANT::from(
            match (p, v.value(p)) {
                (Part::Doc, _) => UIA_DocumentControlTypeId,
                (Part::Link(_), _) => UIA_HyperlinkControlTypeId,
                (_, Value::Range { .. }) => UIA_SliderControlTypeId,
                _ => UIA_ButtonControlTypeId,
            }
            .0,
        ),
        _ => VARIANT::default(),
    }
}

/// Where a slider stands, its end and its step.
pub fn range(v: &Preview, p: Part) -> Option<(f64, f64, f64)> {
    if let Value::Range { at, max, step, .. } = v.value(p) { Some((at, max, step)) } else { None }
}

/// A number for a runtime id, of two numbers with a tag of its own.
pub fn id(p: Part) -> [i32; 2] {
    match p {
        Part::Link(n) => [1, n as i32],
        p => [0, [Part::Doc, Part::Play, Part::Seek, Part::Mute, Part::Volume, Part::Plain, Part::ZoomOut, Part::Fit, Part::ZoomIn, Part::Open, Part::TurnLeft, Part::TurnRight, Part::Crop, Part::Frame, Part::CropCancel, Part::CropSave].iter().position(|x| *x == p).unwrap_or(99) as i32],
    }
}

// ---- the window --------------------------------------------------------------------------------------

impl Ql {
    /// Everything below the window, in the order of Tab.
    fn all(&self) -> Vec<(Part, Rect)> {
        let frame = self.crop.as_ref().map(|c| (Part::Frame, self.on().map_or(Rect::default(), |on| c.rect(on))));
        frame.into_iter().chain(self.view.all()).chain(bar(self).buttons).collect()
    }

    /// The file, where it is in the folder, and all that the window says about it.
    fn tells(&self) -> String {
        let (i, n) = self.index;
        let place = if i > 0 { format!("{i} z {n}") } else { String::new() };
        [&self.entry.name, &place, &facts(self), &note(self)].into_iter().filter(|s| !s.is_empty()).map(|s| s.trim_end_matches('.')).collect::<Vec<_>>().join(", ")
    }
}

/// The part with what it belongs to: link 3 of the next file is another one.
type Of = (Part, u64);

fn of(ql: &Ql, p: Part) -> Of {
    (p, if matches!(p, Part::Link(_)) { ql.view.stamp() } else { 0 })
}

#[implement(IRawElementProviderSimple, IRawElementProviderFragment, IRawElementProviderFragmentRoot)]
struct Root {
    hwnd: isize,
}

#[implement(IRawElementProviderSimple, IRawElementProviderFragment, IInvokeProvider, IToggleProvider, IRangeValueProvider, IValueProvider, IScrollProvider)]
struct Node {
    hwnd: isize,
    of: Of,
}

fn handle(hwnd: isize) -> HWND {
    HWND(hwnd as *mut std::ffi::c_void)
}

fn live<T>(hwnd: isize, f: impl FnOnce(&mut Ql) -> Result<T>) -> Result<T> {
    with_ql(|ql| if ql.hwnd == handle(hwnd) { f(ql) } else { Err(gone()) }).unwrap_or_else(|| Err(gone()))
}

fn node(hwnd: isize, of: Option<Of>) -> Result<IRawElementProviderFragment> {
    of.map_or_else(none, |of| Ok(Node { hwnd, of }.into()))
}

fn root(hwnd: isize) -> IRawElementProviderSimple {
    Root { hwnd }.into()
}

impl IRawElementProviderSimple_Impl for Root_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(OPTIONS)
    }
    fn GetPatternProvider(&self, _: UIA_PATTERN_ID) -> Result<IUnknown> {
        none()
    }
    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> Result<VARIANT> { crate::health::guard(|| {
        // The type and the rest come from the host.
        Ok(match id {
            UIA_ProviderDescriptionPropertyId => VARIANT::from("fm"),
            UIA_ProcessIdPropertyId => VARIANT::from(std::process::id() as i32),
            UIA_NamePropertyId => VARIANT::from(live(self.hwnd, |ql| Ok(ql.tells()))?.as_str()),
            _ => VARIANT::default(),
        })
    }) }
    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> { crate::health::guard(|| {
        unsafe { UiaHostProviderFromHwnd(handle(self.hwnd)) }
    }) }
}

impl IRawElementProviderFragment_Impl for Root_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> { crate::health::guard(|| {
        let to = live(self.hwnd, |ql| {
            let v = ql.all();
            let p = match direction {
                NavigateDirection_FirstChild => v.first(),
                NavigateDirection_LastChild => v.last(),
                _ => None, // parent and siblings: the host window's
            };
            Ok(p.map(|p| of(ql, p.0)))
        })?;
        node(self.hwnd, to)
    }) }
    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut()) // the host window's
    }
    fn BoundingRectangle(&self) -> Result<UiaRect> {
        Ok(UiaRect::default()) // the host window's
    }
    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }
    fn SetFocus(&self) -> Result<()> {
        Ok(())
    }
    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> { crate::health::guard(|| {
        Ok(Root { hwnd: self.hwnd }.into())
    }) }
}

impl IRawElementProviderFragmentRoot_Impl for Root_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> { crate::health::guard(|| {
        let at = live(self.hwnd, |ql| {
            let mut p = POINT { x: x as i32, y: y as i32 };
            unsafe {
                let _ = ScreenToClient(ql.hwnd, &mut p);
            }
            Ok(ql.at(p.x as f32 / ql.scale, p.y as f32 / ql.scale).map(|p| of(ql, p)))
        })?;
        node(self.hwnd, at)
    }) }
    fn GetFocus(&self) -> Result<IRawElementProviderFragment> { crate::health::guard(|| {
        let f = live(self.hwnd, |ql| Ok(ql.focused().map(|p| of(ql, p))))?;
        node(self.hwnd, f)
    }) }
}

impl Node_Impl {
    /// With the part, while it is still there, and its place in the order.
    fn live<T>(&self, f: impl FnOnce(&mut Ql, usize, &[(Part, Rect)]) -> Result<T>) -> Result<T> {
        live(self.hwnd, |ql| {
            let v = ql.all();
            let i = v.iter().position(|p| of(ql, p.0) == self.of).ok_or_else(gone)?;
            f(ql, i, &v)
        })
    }
    fn view<T>(&self, f: impl FnOnce(&Preview, Part) -> T) -> Result<T> {
        self.live(|ql, _, _| Ok(f(&ql.view, self.of.0)))
    }
    fn range(&self) -> Result<(f64, f64, f64)> {
        self.view(range)?.ok_or_else(not_now)
    }
    fn bar(&self, vertical: bool) -> Result<Option<ScrollBar>> {
        self.view(|v, p| bar_for(v, p, vertical))
    }
    fn post(&self, a: Action) {
        let b = Box::into_raw(Box::new((self.of, a)));
        unsafe {
            if PostMessageW(Some(handle(self.hwnd)), crate::win::WM_APP_UIA, WPARAM(0), LPARAM(b as isize)).is_err() {
                drop(Box::from_raw(b));
            }
        }
    }
}

impl IRawElementProviderSimple_Impl for Node_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(OPTIONS)
    }
    fn GetPatternProvider(&self, pattern: UIA_PATTERN_ID) -> Result<IUnknown> { crate::health::guard(|| {
        // The frame of a crop is no button: it says where it is.
        let can = |v: &Preview, p| if p == Part::Frame { pattern == UIA_ValuePatternId } else { has(v, p, pattern) };
        if self.view(can)? { Ok(Node { hwnd: self.hwnd, of: self.of }.into()) } else { none() }
    }) }
    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> Result<VARIANT> { crate::health::guard(|| {
        self.live(|ql, _, _| {
            let p = self.of.0;
            Ok(match id {
                UIA_IsKeyboardFocusablePropertyId => VARIANT::from(ring(ql).contains(&p)),
                UIA_HasKeyboardFocusPropertyId => VARIANT::from(unsafe { GetFocus() } == ql.hwnd && ql.focused() == Some(p)),
                UIA_IsEnabledPropertyId if p == Part::CropSave => VARIANT::from(ql.saves()),
                UIA_ControlTypePropertyId if p == Part::Frame => VARIANT::from(UIA_CustomControlTypeId.0),
                UIA_LocalizedControlTypePropertyId if p == Part::Frame => VARIANT::from("rámeček"),
                _ => property(&ql.view, p, id),
            })
        })
    }) }
    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        none()
    }
}

impl IRawElementProviderFragment_Impl for Node_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> { crate::health::guard(|| {
        if direction == NavigateDirection_Parent {
            return Ok(Root { hwnd: self.hwnd }.into());
        }
        let to = self.live(|ql, i, v| {
            let k = match direction {
                NavigateDirection_NextSibling => Some(i + 1),
                NavigateDirection_PreviousSibling => i.checked_sub(1),
                _ => None,
            };
            Ok(k.and_then(|k| v.get(k)).map(|p| of(ql, p.0)))
        })?;
        node(self.hwnd, to)
    }) }
    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> { crate::health::guard(|| {
        let [a, b] = id(self.of.0);
        Ok(int_array(&[UiaAppendRuntimeId as i32, a, b, self.of.1 as i32]))
    }) }
    fn BoundingRectangle(&self) -> Result<UiaRect> { crate::health::guard(|| {
        self.live(|ql, i, v| Ok(screen_rect(ql.hwnd, ql.scale, v[i].1)))
    }) }
    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }
    fn SetFocus(&self) -> Result<()> { crate::health::guard(|| {
        self.live(|_, _, _| Ok(()))?;
        self.post(Action::Focus);
        Ok(())
    }) }
    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> { crate::health::guard(|| {
        Ok(Root { hwnd: self.hwnd }.into())
    }) }
}

impl IInvokeProvider_Impl for Node_Impl {
    fn Invoke(&self) -> Result<()> { crate::health::guard(|| {
        self.live(|_, _, _| Ok(()))?;
        self.post(Action::Press);
        Ok(())
    }) }
}

impl IToggleProvider_Impl for Node_Impl {
    fn Toggle(&self) -> Result<()> { crate::health::guard(|| {
        self.live(|_, _, _| Ok(()))?;
        self.post(Action::Press);
        Ok(())
    }) }
    fn ToggleState(&self) -> Result<ToggleState> { crate::health::guard(|| {
        Ok(if self.view(|v, p| v.value(p))? == Value::Toggle(true) { ToggleState_On } else { ToggleState_Off })
    }) }
}

impl IRangeValueProvider_Impl for Node_Impl {
    fn SetValue(&self, v: f64) -> Result<()> { crate::health::guard(|| {
        self.range()?;
        self.post(Action::Set(v));
        Ok(())
    }) }
    fn Value(&self) -> Result<f64> {
        Ok(self.range()?.0)
    }
    fn IsReadOnly(&self) -> Result<BOOL> {
        Ok(false.into())
    }
    fn Maximum(&self) -> Result<f64> {
        Ok(self.range()?.1)
    }
    fn Minimum(&self) -> Result<f64> {
        Ok(0.0)
    }
    fn LargeChange(&self) -> Result<f64> {
        Ok(self.range()?.2)
    }
    fn SmallChange(&self) -> Result<f64> {
        Ok(self.range()?.2)
    }
}

impl IValueProvider_Impl for Node_Impl {
    fn SetValue(&self, _: &windows_core::PCWSTR) -> Result<()> {
        Err(not_now())
    }
    fn Value(&self) -> Result<BSTR> { crate::health::guard(|| {
        let words = self.live(|ql, _, _| Ok(ql.crop.as_ref().filter(|_| self.of.0 == Part::Frame).map(Crop::value).or_else(|| text(&ql.view, self.of.0))));
        Ok(BSTR::from(words?.unwrap_or_default()))
    }) }
    fn IsReadOnly(&self) -> Result<BOOL> {
        Ok(true.into())
    }
}

impl IScrollProvider_Impl for Node_Impl {
    fn Scroll(&self, across: ScrollAmount, down: ScrollAmount) -> Result<()> { crate::health::guard(|| {
        for (amount, vertical) in [(across, false), (down, true)] {
            if amount != ScrollAmount_NoAmount {
                let b = self.bar(vertical)?.ok_or_else(not_now)?;
                self.post(Action::Scroll(vertical, scrolled(&b, amount, 18.0)));
            }
        }
        Ok(())
    }) }
    fn SetScrollPercent(&self, across: f64, down: f64) -> Result<()> { crate::health::guard(|| {
        for (percent, vertical) in [(across, false), (down, true)] {
            if percent == UIA_ScrollPatternNoScroll {
                continue;
            }
            let b = self.bar(vertical)?.ok_or_else(not_now)?;
            if !(0.0..=100.0).contains(&percent) {
                return Err(Error::from_hresult(windows::Win32::Foundation::E_INVALIDARG));
            }
            self.post(Action::Scroll(vertical, b.max() * percent as f32 / 100.0));
        }
        Ok(())
    }) }
    fn HorizontalScrollPercent(&self) -> Result<f64> {
        Ok(self.bar(false)?.map_or(UIA_ScrollPatternNoScroll, |b| (b.pos / b.max() * 100.0).clamp(0.0, 100.0) as f64))
    }
    fn VerticalScrollPercent(&self) -> Result<f64> {
        Ok(self.bar(true)?.map_or(UIA_ScrollPatternNoScroll, |b| (b.pos / b.max() * 100.0).clamp(0.0, 100.0) as f64))
    }
    fn HorizontalViewSize(&self) -> Result<f64> {
        Ok(self.bar(false)?.map_or(100.0, |b| (b.view / b.len * 100.0) as f64))
    }
    fn VerticalViewSize(&self) -> Result<f64> {
        Ok(self.bar(true)?.map_or(100.0, |b| (b.view / b.len * 100.0) as f64))
    }
    fn HorizontallyScrollable(&self) -> Result<BOOL> {
        Ok(self.bar(false)?.is_some().into())
    }
    fn VerticallyScrollable(&self) -> Result<BOOL> {
        Ok(self.bar(true)?.is_some().into())
    }
}

// ---- actions, done on the window's own turn -----------------------------------------------------------

enum Action {
    Press,
    Focus,
    Set(f64),
    /// Up and down (true) or sideways, to this position.
    Scroll(bool, f32),
}

/// WM_APP_UIA. The part is looked up again; nothing is done under a press.
pub fn act(l: LPARAM) {
    let (what, a) = *unsafe { Box::from_raw(l.0 as *mut (Of, Action)) };
    let p = what.0;
    let there = with_ql(|ql| ql.pressed.is_none() && !ql.view.pressed() && !ql.crop.as_ref().is_some_and(Crop::pressed) && ql.all().iter().any(|x| of(ql, x.0) == what));
    if there != Some(true) {
        return;
    }
    if matches!(a, Action::Press) {
        return press(p);
    }
    let hwnd = with_ql(|ql| {
        match a {
            Action::Focus => ql.focus = Some(p).filter(|p| ring(ql).contains(p)),
            Action::Set(v) => ql.view.set(p, v, true),
            Action::Scroll(vertical, to) => {
                if let Some(b) = bar_for(&ql.view, p, vertical) {
                    ql.view.scroll_to(b.area, to.clamp(0.0, b.max()));
                }
            }
            Action::Press => {}
        }
        ql.invalidate();
        ql.hwnd
    });
    if let (Action::Focus, Some(h)) = (a, hwnd) {
        unsafe {
            let _ = SetFocus(Some(h));
        }
    }
}

// ---- the window's side ----------------------------------------------------------------------------------

/// WM_GETOBJECT for UiaRootObjectId.
pub fn get_object(hwnd: HWND, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { UiaReturnRawElementProvider(hwnd, w, l, &root(hwnd.0 as isize)) }
}

/// WM_DESTROY: clients drop their providers for this window.
pub fn forget(hwnd: HWND) {
    SEEN.set(None);
    unsafe {
        UiaReturnRawElementProvider(hwnd, WPARAM(0), LPARAM(0), None::<&IRawElementProviderSimple>);
    }
}

/// What readers were told.
struct Seen {
    path: PathBuf,
    /// The window's name, once the file is read.
    name: String,
    page: Option<(usize, usize)>,
    note: String,
    /// What came of a turn or a crop, and where the frame of a crop is.
    said: String,
    frame: String,
    /// How the picture of this file stands ([`Ql::stand`]).
    stand: (PathBuf, u8),
    parts: Vec<(Of, Value)>,
    focus: Option<Of>,
}

thread_local! {
    static SEEN: RefCell<Option<Seen>> = const { RefCell::new(None) };
}

/// A picture that turns looks the same to who does not see it. Nothing of another file.
fn turned(was: &(PathBuf, u8), is: &(PathBuf, u8)) -> Option<&'static str> {
    match (is.1 + 4 - was.1) % 4 {
        _ if was.0 != is.0 => None,
        1 => Some("Otočeno doprava"),
        2 => Some("Otočeno o 180 stupňů"),
        3 => Some("Otočeno doleva"),
        _ => None,
    }
}

/// After every paint: tells listening clients what changed. Outside `with_ql`, for raising an event
/// may ask the providers at once.
pub fn after_paint(hwnd: HWND) {
    if !unsafe { UiaClientsAreListening() }.as_bool() {
        return;
    }
    let now = with_ql(|ql| Seen {
        path: ql.path.clone(),
        name: if ql.quiet || ql.view.returns() { String::new() } else { ql.tells() },
        page: ql.view.flow.page_now(),
        note: note(ql),
        said: ql.said.as_ref().map_or(String::new(), |s| s.0.clone()),
        frame: ql.crop.as_ref().map_or(String::new(), Crop::value),
        stand: (ql.path.clone(), ql.stand()),
        parts: ql.all().iter().map(|p| (of(ql, p.0), ql.view.value(p.0))).collect(),
        focus: ql.focused().filter(|_| unsafe { GetFocus() } == ql.hwnd).map(|p| of(ql, p)),
    });
    let Some(mut now) = now else { return };
    let h = hwnd.0 as isize;
    let provider = |of: Of| -> IRawElementProviderSimple { Node { hwnd: h, of }.into() };
    let say = |s: &str| unsafe {
        let _ = UiaRaiseNotificationEvent(&root(h), NotificationKind_Other, NotificationProcessing_ImportantMostRecent, &BSTR::from(s), &BSTR::from("fm"));
    };
    let prev = SEEN.with(|s| s.borrow_mut().take());
    let (was, is) = (prev.as_ref().map(|p| p.name.clone()).unwrap_or_default(), now.name.clone());
    // Still being read: what was told stays, and the news come in one piece.
    if is.is_empty() {
        now.name = was.clone();
        now.note = prev.as_ref().map(|p| p.note.clone()).unwrap_or_default();
        now.path = prev.as_ref().map(|p| p.path.clone()).unwrap_or_default();
    }
    let (words, frame, stand) = (now.said.clone(), now.frame.clone(), now.stand.clone());
    let (told, page, note) = (now.path.clone(), now.page, now.note.clone());
    let (parts, focus) = (now.parts.iter().map(|p| p.0).collect::<Vec<_>>(), now.focus);
    let values: Vec<(Of, Value, Value)> = prev
        .iter()
        .flat_map(|p| &p.parts)
        .filter_map(|(o, old)| {
            let new = &now.parts.iter().find(|n| n.0 == *o)?.1;
            let changed = match (old, new) {
                // Playing moves it on by less from frame to frame; more is somebody's doing.
                (Value::Range { at: a, step, .. }, Value::Range { at: b, .. }) => (a - b).abs() >= step * 0.9,
                (a, b) => a != b && matches!((a, b), (Value::Toggle(_), Value::Toggle(_))),
            };
            changed.then(|| (*o, old.clone(), new.clone()))
        })
        .collect();
    SEEN.with(|s| *s.borrow_mut() = Some(now));
    let Some(prev) = prev else { return };
    unsafe {
        if prev.parts.iter().map(|p| p.0).ne(parts.iter().copied()) {
            let _ = UiaRaiseStructureChangedEvent(&root(h), StructureChangeType_ChildrenInvalidated, std::ptr::null_mut(), 0);
        }
        if !is.is_empty() && was != is {
            let _ = UiaRaiseAutomationPropertyChangedEvent(&root(h), UIA_NamePropertyId, &VARIANT::from(was.as_str()), &VARIANT::from(is.as_str()));
            match page.filter(|_| prev.path == told) {
                _ if prev.path != told => say(&is),
                _ if prev.note != note => say(&note),
                Some((i, n)) if prev.page != page => say(&format!("strana {i} z {n}")),
                _ => {}
            }
        }
        // (Where the frame begins is read with the focus.)
        if prev.frame != frame && !prev.frame.is_empty() && !frame.is_empty() {
            say(&frame);
        }
        if prev.said != words && !words.is_empty() {
            say(&words);
        } else if let Some(way) = turned(&prev.stand, &stand) {
            say(way);
        }
        for (o, old, new) in values {
            let bit = |v: &Value| VARIANT::from(if *v == Value::Toggle(true) { ToggleState_On.0 } else { ToggleState_Off.0 });
            let _ = match (&old, &new) {
                (Value::Range { at: a, .. }, Value::Range { at: b, .. }) => UiaRaiseAutomationPropertyChangedEvent(&provider(o), UIA_RangeValueValuePropertyId, &VARIANT::from(*a), &VARIANT::from(*b)),
                _ => UiaRaiseAutomationPropertyChangedEvent(&provider(o), UIA_ToggleToggleStatePropertyId, &bit(&old), &bit(&new)),
            };
        }
        if prev.focus != focus {
            let _ = UiaRaiseAutomationEvent(&focus.map_or_else(|| root(h), provider), UIA_AutomationFocusChangedEventId);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is pressed is heard, and nothing when the turn has only got into the file.
    #[test]
    fn a_turn_is_told() {
        let (mut ql, _) = super::super::tests::painted();
        ql.path = PathBuf::from(r"C:\fm-uia\a.jpg");
        let mut was = (ql.path.clone(), ql.stand());
        let mut heard = |ql: &Ql| {
            let is = (ql.path.clone(), ql.stand());
            turned(&std::mem::replace(&mut was, is.clone()), &is)
        };
        let press = |ql: &Ql, q| turn::press(&ql.path, q);
        press(&ql, 1);
        assert_eq!(heard(&ql), Some("Otočeno doprava"));
        // Two before the next frame.
        press(&ql, 1);
        press(&ql, 1);
        assert_eq!(heard(&ql), Some("Otočeno o 180 stupňů"));
        press(&ql, 3);
        assert_eq!((heard(&ql), heard(&ql)), (Some("Otočeno doleva"), None));
        // Written, as `over` has it.
        assert_eq!(turn::begin(), [(ql.path.clone(), 2)]);
        QL.with(|q| *q.borrow_mut() = Some(Box::new(ql)));
        super::super::over(HWND::default(), crate::actions::Act::Turn(2), std::path::Path::new(r"C:\fm-uia\a.jpg"), true, None, None, "");
        let mut ql = *QL.with(|q| q.borrow_mut().take()).unwrap();
        assert_eq!((heard(&ql), ql.stand()), (None, 2));
        // Taken back with Ctrl+Z, and another file.
        press(&ql, 1);
        heard(&ql);
        turn::forget(&ql.path);
        assert_eq!(heard(&ql), Some("Otočeno doleva"));
        (ql.path, ql.stands) = (PathBuf::from(r"C:\fm-uia\b.jpg"), 0);
        assert_eq!(heard(&ql), None);
    }

    /// The tree over a document with a link: names and order, what each can do, a link that belongs
    /// to another file, and a call while the state is away.
    #[test]
    fn the_window_has_a_tree() {
        let (mut ql, _) = super::super::tests::painted();
        ql.index = (2, 9);
        QL.with(|q| *q.borrow_mut() = Some(Box::new(ql)));
        let r: IRawElementProviderFragment = Root { hwnd: 0 }.into();
        let text = |p: &IRawElementProviderFragment, id| unsafe { p.cast::<IRawElementProviderSimple>().unwrap().GetPropertyValue(id) }.unwrap().to_string();
        assert!(text(&r, UIA_NamePropertyId).starts_with("a.txt, 2 z 9, "), "{}", text(&r, UIA_NamePropertyId));
        let mut v = Vec::new();
        let mut at = unsafe { r.Navigate(NavigateDirection_FirstChild) };
        while let Ok(p) = at {
            at = unsafe { p.Navigate(NavigateDirection_NextSibling) };
            v.push(p);
        }
        assert_eq!(v.iter().map(|p| text(p, UIA_NamePropertyId)).collect::<Vec<_>>(), ["Obsah souboru", "odkazem na návod", "Otevřít"]);
        assert_eq!(text(&v[2], UIA_AcceleratorKeyPropertyId), "Enter");
        let can = |p: &IRawElementProviderFragment| [UIA_ScrollPatternId, UIA_ValuePatternId, UIA_InvokePatternId].map(|x| unsafe { p.cast::<IRawElementProviderSimple>().unwrap().GetPatternProvider(x) }.is_ok());
        assert_eq!([can(&v[0]), can(&v[1]), can(&v[2])], [[true, true, false], [false, true, true], [false, false, true]]);
        let words = unsafe { v[0].cast::<IValueProvider>().unwrap().Value() }.unwrap().to_string();
        assert!(words.starts_with("Zpráva o měření\n") && words.len() < 65 << 10);
        assert_eq!(unsafe { v[1].cast::<IValueProvider>().unwrap().Value() }.unwrap().to_string(), "https://example.test/navod");
        let there = |p: &IRawElementProviderFragment| unsafe { p.Navigate(NavigateDirection_PreviousSibling) }.map(|_| ()).map_err(|e| e.code().0 as u32);
        assert_eq!(with_ql(|_| there(&v[2])), Some(Err(UIA_E_ELEMENTNOTAVAILABLE)));
        // The next file has a link 0 of its own.
        with_ql(|ql| ql.view.forget_file());
        assert_eq!((there(&v[1]), there(&v[2])), (Err(UIA_E_ELEMENTNOTAVAILABLE), Ok(())));
        QL.with(|q| q.borrow_mut().take());
        assert_eq!(there(&v[2]), Err(UIA_E_ELEMENTNOTAVAILABLE));
    }
}
