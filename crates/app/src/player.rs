//! Playing a video or a sound in the preview. A stub until the media branch.
use crate::geom::Rect;
use crate::gfx::Canvas;
use crate::preview::{Job, Part, Step, Value, What, post};
use crate::theme::Theme;
use std::time::Duration;
use windows::Win32::{
    Foundation::{HWND, RECT},
    UI::Input::KeyboardAndMouse::VIRTUAL_KEY,
};

/// False while this is a stub: video and sound go to the type's preview handler as before.
pub const BUILT: bool = false;

pub struct Player;

/// What the playing side sends ([`What::Player`]).
pub struct Event;

impl Player {
    /// Plays the job's file in `window`, not before `after`: a held arrow key must not start fifty.
    pub fn new(job: Job, _window: HWND, _after: Duration) -> Player {
        post(job.id, job.generation, What::Player(Event));
        Player
    }

    pub fn accept(&mut self, _: Event) -> Step {
        Step::Failed(String::new())
    }

    /// The controls, in `strip`; the picture has a window of its own over `area` ([`Player::put`]).
    pub fn draw(&mut self, _c: &mut Canvas, _t: &Theme, _area: Rect, _strip: Rect, _hover: Option<Part>, _focus: Option<Part>) {}

    /// The controls as drawn last, in the order of Tab.
    pub fn parts(&self) -> Vec<(Part, Rect)> {
        Vec::new()
    }

    pub fn state(&self, _: Part) -> Value {
        Value::Button
    }

    /// Its name and its key in Quick Look.
    pub fn label(&self, _: Part) -> (String, &'static str) {
        Default::default()
    }

    pub fn press(&mut self, _: Part) {}

    /// A slider to `v`, within the limits [`Player::state`] gives. `last`: let go, not dragged on.
    pub fn set(&mut self, _: Part, _v: f64, _last: bool) {}

    /// Notches of the wheel over a control, up is positive. False: not for this one.
    pub fn wheel(&mut self, _: Part, _notches: f32) -> bool {
        false
    }

    /// A key of Quick Look. False: not one of the player's.
    pub fn key(&mut self, _: VIRTUAL_KEY, _shift: bool) -> bool {
        false
    }

    /// The area of the picture, in the window's pixels.
    pub fn put(&mut self, _: RECT) {}

    /// Something is drawn over the preview.
    pub fn cover(&mut self, _on: bool) {}

    pub fn pause(&mut self) {}

    /// Now and then, for what takes too long. True while it wants to be asked again.
    pub fn tick(&mut self) -> bool {
        false
    }

    /// The second line of the card: title and artist, or what does not work.
    pub fn says(&self) -> Option<String> {
        None
    }
}
