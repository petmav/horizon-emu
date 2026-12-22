//! A host window that shows the console's screen while the machine runs.
//!
//! The window shows what someone looking at the console would see: the
//! picture the display controller sends when the panel is awake and the
//! backlight is lit, and darkness otherwise. It is redrawn from the
//! machine's state at the host display's pace, whatever the guest is doing.
//! Holding the left mouse button on the picture touches the screen there.
//! The keyboard is the pair of Joy-Con: [`RAILS_KEY`] slides them onto the
//! rails or off, [`KEYS`] are their buttons and [`STICK_KEYS`] push their
//! sticks (WASD the left one, IJKL the right one, all the way).
//! [`POWER_KEY`] is the console's power button. A gamepad of the host (the
//! user's own Joy-Con, a Pro Controller, another pad: see
//! [`horizon_emu::host_pad`]) holds the Joy-Con's buttons and pushes their
//! sticks too, beside the keys, while the program is the one in front.
//!
//! AppKit only lets a process's first thread own windows, so the window
//! belongs to the thread that called `main` and the machine runs on others.
//!
//! Sizes and positions are the window system's logical ones: on a scaled
//! display (a Retina Mac, or Windows scaling, the program declaring no DPI
//! awareness) the system stretches the picture, and the pointer is given in
//! the same units as the window's size.

use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, Instant},
};

use font8x8::legacy::BASIC_LEGACY;
use horizon_emu::{
    host_pad::HostPads,
    machine::Machine,
    soc::{
        dc::NoFrame,
        joycon::{Button, Pad, Stick},
    },
};
use minifb::{Key, KeyRepeat, MouseButton, MouseMode, ScaleMode, Window, WindowOptions};
#[cfg(target_os = "macos")]
use objc2::MainThreadMarker;
#[cfg(target_os = "macos")]
use objc2_app_kit::NSApplication;

const TITLE: &str = "horizon-emu";
/// The keys one looks for first, for the title of a running machine's window.
const TITLE_KEYS: &str = "A: Space/Enter   B: B/Backspace   X: X   Y: Y   Arrows   +: =   HOME: H";
/// Size of the console's screen, used until the machine has a picture.
const INITIAL_SIZE: (usize, usize) = (1280, 720);
const REFRESH_RATE: usize = 60;

/// Size of a character of the log, in pixels of the picture, and the
/// distance between the tops of two lines.
const GLYPH_SIZE: usize = 8;
const LINE_PITCH: usize = 10;
/// How much of the log is shown: its newest lines, each cut to a width.
const LOG_ROWS: usize = 34;
const LOG_COLUMNS: usize = 96;
/// How many lines are kept for when the window is taller than it is now.
const LOG_KEPT: usize = 256;
const LOG_COLOR: u32 = 0x00E8_E8E8;

/// Which keys hold which button of the Joy-Con. The letters around them push
/// the sticks ([`STICK_KEYS`]), A among them.
const KEYS: [(&[Key], Button); 18] = [
    (&[Key::Space, Key::Enter], Button::A),
    (&[Key::B, Key::Backspace], Button::B),
    (&[Key::X], Button::X),
    (&[Key::Y], Button::Y),
    (&[Key::U], Button::L),
    (&[Key::R, Key::O], Button::R),
    (&[Key::Q], Button::ZL),
    (&[Key::E], Button::ZR),
    (&[Key::Up], Button::UP),
    (&[Key::Down], Button::DOWN),
    (&[Key::Left], Button::LEFT),
    (&[Key::Right], Button::RIGHT),
    (&[Key::Equal], Button::PLUS),
    (&[Key::Minus], Button::MINUS),
    (&[Key::H], Button::HOME),
    (&[Key::C], Button::CAPTURE),
    (&[Key::Comma], Button::LEFT_STICK),
    (&[Key::Period], Button::RIGHT_STICK),
];

/// The key that holds the console's power button.
const POWER_KEY: Key = Key::P;

/// The key that slides the Joy-Con onto the rails or off. Not the backtick:
/// minifb's macOS key table has no entry for it (keycode 0x32 is unknown).
const RAILS_KEY: Key = Key::Tab;

/// Which keys push which stick: up, down, left, right.
const STICK_KEYS: [(Stick, [Key; 4]); 2] = [
    (Stick::Left, [Key::W, Key::S, Key::A, Key::D]),
    (Stick::Right, [Key::I, Key::K, Key::J, Key::L]),
];

/// The emulator's own log lines, drawn over the top right corner of the
/// window's picture. They are the host talking, not something the
/// console's screen shows; screenshots do not have them.
#[derive(Default)]
pub struct LogOverlay(Mutex<VecDeque<String>>);

impl LogOverlay {
    pub fn push(&self, line: &str) {
        let mut lines = self.0.lock().unwrap();
        if lines.len() == LOG_KEPT {
            lines.pop_front();
        }
        lines.push_back(line.chars().take(LOG_COLUMNS).collect());
    }

    /// Draws the newest lines into `pixels`, a picture `width` wide, on a
    /// darkened patch so that they read on any picture.
    fn draw(&self, pixels: &mut [u32], width: usize) {
        let lines = self.0.lock().unwrap();
        let shown = lines.len().min(LOG_ROWS);
        let lines = lines.iter().skip(lines.len() - shown);
        let columns = lines.clone().map(|line| line.len()).max().unwrap_or(0);
        let patch = (columns * GLYPH_SIZE + GLYPH_SIZE).min(width);
        let (left, height) = (width - patch, pixels.len() / width.max(1));
        for row in pixels
            .chunks_exact_mut(width.max(1))
            .take((shown * LINE_PITCH + 4).min(height) * usize::from(shown > 0))
        {
            for pixel in &mut row[left..] {
                *pixel = *pixel >> 2 & 0x003F_3F3F;
            }
        }
        for (index, line) in lines.enumerate() {
            let top = 2 + index * LINE_PITCH;
            if top + GLYPH_SIZE > height {
                break;
            }
            for (column, character) in line.bytes().enumerate() {
                let glyph =
                    BASIC_LEGACY[usize::from(if character < 0x80 { character } else { b'?' })];
                let x = left + GLYPH_SIZE / 2 + column * GLYPH_SIZE;
                if x + GLYPH_SIZE > width {
                    break;
                }
                for (y, bits) in glyph.into_iter().enumerate() {
                    for bit in (0..GLYPH_SIZE).filter(|bit| bits >> bit & 1 != 0) {
                        pixels[(top + y) * width + x + bit] = LOG_COLOR;
                    }
                }
            }
        }
    }
}

/// How many pictures the console presents before a button it was told of
/// changes again, and how long that is waited for where it presents none.
const PICTURES_HELD: u64 = 3;
const LONGEST_HELD: Duration = Duration::from_millis(500);

/// A button, or a finger, between the host and the console. Programs look at
/// the buttons once per picture, and a tap is over between two of them where
/// the host draws only a few in a second. So the console is told of a change
/// only when it has had the time to see the one before: a tap lasts longer,
/// and a second one made meanwhile follows it.
#[derive(Default, Clone, Copy)]
struct Tap {
    /// Whether the user holds it.
    down: bool,
    /// Whether the console was told that it is held.
    told: bool,
    /// Whether it was pressed anew since the console was told.
    again: bool,
    /// When the console was told: the pictures presented by then, the time.
    since: Option<(u64, Instant)>,
}

impl Tap {
    /// Takes in whether it is held now, `pictures` having been presented.
    /// True if the console is to be told of a change.
    fn step(&mut self, down: bool, pictures: u64, now: Instant) -> bool {
        self.again |= down && !self.down;
        self.down = down;
        let seen = self.since.is_none_or(|(before, at)| {
            pictures.abs_diff(before) >= PICTURES_HELD || now.duration_since(at) >= LONGEST_HELD
        });
        let next = match self.told {
            true => self.down && !self.again,
            false => self.down || self.again,
        };
        if !seen || next == self.told {
            return false;
        }
        if next {
            self.again = false;
        }
        self.told = next;
        self.since = Some((pictures, now));
        true
    }
}

pub struct ScreenWindow {
    window: Window,
    /// The picture last shown, a `0x00RRGGBB` word per pixel.
    pixels: Vec<u32>,
    size: (usize, usize),
    /// Why the screen last had no picture, so that each reason is reported
    /// once.
    problem: Option<NoFrame>,
    /// Where the mouse last touched the screen, as the machine was told.
    /// Changes only are passed on, so `--touch` fingers are left alone.
    touching: Option<(u16, u16)>,
    finger: Tap,
    /// Which of [`KEYS`] are down. Changes only are passed on, so `--press`
    /// is left alone.
    held: [Tap; KEYS.len()],
    /// Whether [`POWER_KEY`] was down, as the machine was told.
    power_held: bool,
    /// Which of [`STICK_KEYS`] are down.
    stick_keys: [[Tap; 4]; 2],
    /// Where the keys last pushed each stick, as the machine was told.
    sticks: [(i8, i8); 2],
    /// The host's gamepads, unless they are left alone, and what they
    /// last did, as the machine was told.
    pads: Option<HostPads>,
    pad: Pad,
    /// The buttons they hold, by their bit in [`Pad::buttons`].
    pad_buttons: [Tap; 32],
}

impl ScreenWindow {
    /// `pads` is what reads the host's gamepads, if they are to play.
    pub fn open(pads: Option<HostPads>) -> Result<Self, String> {
        let options = WindowOptions {
            resize: true,
            scale_mode: ScaleMode::AspectRatioStretch,
            ..WindowOptions::default()
        };
        let (width, height) = INITIAL_SIZE;
        let mut window = Window::new(&format!("{TITLE}   |   {TITLE_KEYS}"), width, height, options)
            .map_err(|error| format!("cannot open a window: {error}"))?;
        window.set_target_fps(REFRESH_RATE);
        Ok(Self {
            window,
            pixels: vec![0; width * height],
            size: INITIAL_SIZE,
            problem: None,
            touching: None,
            finger: Tap::default(),
            held: [Tap::default(); KEYS.len()],
            power_held: false,
            stick_keys: [[Tap::default(); 4]; 2],
            sticks: [(0, 0); 2],
            pads,
            pad: Pad::default(),
            pad_buttons: [Tap::default(); 32],
        })
    }

    /// Marks the window as showing a machine that no longer runs.
    pub fn set_stopped(&mut self) {
        self.window.set_title(&format!("{TITLE} (stopped)"));
    }

    /// Shows the machine's screen as it is now, with `log` over its top
    /// right corner, and waits for the next refresh. `false` once the user
    /// has closed the window.
    pub fn show(&mut self, machine: &Machine, log: &LogOverlay) -> bool {
        if !self.window.is_open() {
            return false;
        }
        let problem = match machine.screen() {
            Ok(screen) if screen.panel_on && screen.backlight_on => {
                let frame = &screen.frame;
                self.size = (frame.width as usize, frame.height as usize);
                // Already in the window's 0x00RRGGBB words; the log is
                // drawn over a copy, the frame being shared.
                self.pixels.clear();
                self.pixels.extend_from_slice(&frame.pixels);
                None
            }
            // A picture nobody can see.
            Ok(_) | Err(NoFrame::NotRunning) => {
                self.pixels.fill(0);
                None
            }
            Err(problem) => {
                self.pixels.fill(0);
                Some(problem)
            }
        };
        if let Some(problem) = &problem
            && self.problem.as_ref() != Some(problem)
        {
            eprintln!("screen: no picture, {problem}");
        }
        self.problem = problem;
        let (width, height) = self.size;
        self.pixels.resize(width * height, 0);
        log.draw(&mut self.pixels, width);
        if let Err(error) = self.window.update_with_buffer(&self.pixels, width, height) {
            eprintln!("horizon-emu: cannot draw to the window: {error}");
            return false;
        }
        // A held left button over the picture is a finger on the glass.
        let (pictures, now) = (machine.display_flips(), Instant::now());
        let mouse = self.finger();
        self.finger.step(mouse.is_some(), pictures, now);
        let finger = match self.finger {
            Tap { told: false, .. } => None,
            // Lifted, or put down elsewhere, before the console saw it here.
            Tap { again: true, .. } => self.touching,
            _ => mouse.or(self.touching),
        };
        if finger != self.touching && machine.set_touch(finger) {
            self.touching = finger;
        }
        if self.window.is_key_pressed(RAILS_KEY, KeyRepeat::No) {
            machine.seat_joycons(!machine.joycons_seated());
        }
        for ((keys, button), held) in KEYS.into_iter().zip(&mut self.held) {
            let down = keys.iter().any(|&key| self.window.is_key_down(key));
            if held.step(down, pictures, now) {
                machine.press(button, held.told);
            }
        }
        let down = self.window.is_key_down(POWER_KEY);
        if down != self.power_held {
            machine.press_power(down);
            self.power_held = down;
        }
        for (((stick, keys), taps), last) in
            STICK_KEYS.into_iter().zip(&mut self.stick_keys).zip(&mut self.sticks)
        {
            for (key, tap) in keys.into_iter().zip(taps.iter_mut()) {
                tap.step(self.window.is_key_down(key), pictures, now);
            }
            let [up, down, left, right] = taps.map(|tap| i8::from(tap.told));
            let pushed = (right - left, up - down);
            if pushed != *last {
                machine.set_stick(stick, f32::from(pushed.0), f32::from(pushed.1));
                *last = pushed;
            }
        }
        if let Some(pads) = &mut self.pads {
            // As with the keys, the program in front is the one played.
            let front = in_front(&mut self.window);
            let mut pad = pads.poll(front, |line| {
                eprintln!("{line}");
                log.push(&line);
            });
            let mut buttons = 0;
            for (bit, tap) in self.pad_buttons.iter_mut().enumerate() {
                tap.step(pad.buttons >> bit & 1 != 0, pictures, now);
                buttons |= u32::from(tap.told) << bit;
            }
            pad.buttons = buttons;
            if pad != self.pad {
                machine.set_pad(pad);
                self.pad = pad;
            }
        }
        true
    }

    /// Where the mouse holds a finger to the screen: the left button down
    /// over the picture, in screen coordinates (1280x720, origin top left).
    /// `ScaleMode::AspectRatioStretch` centres the picture in the window,
    /// scaled to fit; the bars beside it are not the screen.
    fn finger(&self) -> Option<(u16, u16)> {
        if !self.window.get_mouse_down(MouseButton::Left) {
            return None;
        }
        let (mouse_x, mouse_y) = self.window.get_unscaled_mouse_pos(MouseMode::Pass)?;
        let (window_width, window_height) = self.window.get_size();
        let (window_width, window_height) = (window_width as f32, window_height as f32);
        let (width, height) = (self.size.0 as f32, self.size.1 as f32);
        let scale = (window_width / width).min(window_height / height);
        let x = (mouse_x - (window_width - width * scale) / 2.0) / scale;
        let y = (mouse_y - (window_height - height * scale) / 2.0) / scale;
        ((0.0..width).contains(&x) && (0.0..height).contains(&y))
            .then(|| ((x * 1280.0 / width) as u16, (y * 720.0 / height) as u16))
    }
}

/// Whether the program is the one in front.
#[cfg(target_os = "macos")]
fn in_front(_window: &mut Window) -> bool {
    // The window belongs to the main thread, which this is.
    MainThreadMarker::new().is_some_and(|main| NSApplication::sharedApplication(main).isActive())
}

/// Whether the window, the program's only one, has the focus.
#[cfg(not(target_os = "macos"))]
fn in_front(window: &mut Window) -> bool {
    window.is_active()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the console is told when the button is as `down` says at each
    /// step of 20 ms, a picture being presented every `steps_per_picture`.
    fn told(down: &[bool], steps_per_picture: u64) -> Vec<bool> {
        let (mut tap, start) = (Tap::default(), Instant::now());
        (0..)
            .zip(down)
            .map(|(step, &down)| {
                let now = start + Duration::from_millis(20) * step;
                tap.step(down, u64::from(step) / steps_per_picture, now);
                tap.told
            })
            .collect()
    }

    #[test]
    fn a_tap_lasts_until_the_console_saw_it() {
        // 40 ms at 10 pictures in a second.
        let mut down = [false; 40];
        down[..2].fill(true);
        assert_eq!(told(&down, 5).iter().filter(|&&held| held).count(), 15);
        // Without any picture it ends all the same.
        assert_eq!(told(&down, 1000).iter().filter(|&&held| held).count(), 25);
        // What is held longer is let go of at once.
        down[..20].fill(true);
        assert_eq!(told(&down, 5), down);
    }

    #[test]
    fn a_second_tap_made_meanwhile_follows() {
        let mut down = [false; 80];
        for step in [0, 1, 4, 5] {
            down[step] = true;
        }
        let told = told(&down, 5);
        let presses = told.windows(2).filter(|pair| !pair[0] && pair[1]).count();
        assert!(told[0] && presses == 1 && !told[79], "{told:?}");
    }

    #[test]
    fn no_key_does_two_things() {
        let buttons = KEYS.iter().flat_map(|(keys, _)| keys.iter().copied());
        let sticks = STICK_KEYS.iter().flat_map(|(_, keys)| keys.iter().copied());
        let all: Vec<Key> = buttons.chain(sticks).chain([POWER_KEY, RAILS_KEY]).collect();
        for (index, key) in all.iter().enumerate() {
            assert!(!all[..index].contains(key), "{key:?}");
        }
    }
}
