//! A gamepad of the host at the console's controls: the user's own Joy-Con,
//! a Pro Controller or another pad connected to the host, read through
//! Apple's GameController framework on macOS (below) and through gilrs
//! elsewhere (module `host_pad/gilrs_pads.rs`), and turned into what the emulated pair of
//! Joy-Con is made to do ([`Pad`], [`crate::machine::Machine::set_pad`]).
//! The emulated Joy-Con stay where they are (on the rails or off); the
//! host's pad holds their buttons and pushes their sticks, as the keys of
//! the emulator's window do.
//!
//! # What the framework gives
//!
//! `GCController.controllers` lists the pads connected; each has a
//! `physicalInputProfile` whose `buttons` and `dpads` dictionaries name
//! its elements (`GCInputButtonA` is "Button A", and so on: Apple,
//! *GameController/GCInputNames.h*), read here by polling
//! (`GCControllerButtonInput.isPressed`, `GCControllerAxisInput.value`).
//!
//! Observed on macOS 26.6 with a pair of Joy-Con paired over Bluetooth:
//!
//! * The list is empty in a process whose main thread runs no run loop,
//!   and has the pad once the main run loop has run, in a command-line
//!   process that is never the active application too. So [`HostPads`]
//!   belongs to the main thread of a program that runs one (a window's
//!   event loop does).
//! * Two Joy-Con are one controller, `productCategory` "Nintendo Switch
//!   Joy-Con (L/R)", `vendorName` "Joy-Con (L/R)", with the elements
//!   Button A, B, X, Y, Home, Menu, Options, Left and Right Shoulder, Left
//!   and Right Trigger, Left and Right Thumbstick Button, Direction Pad,
//!   Left and Right Thumbstick. There is no "Button Share": the Capture
//!   button of a fused pair is not to be had.
//!
//! The other categories are the framework's own strings ("Nintendo Switch
//! Joy-Con (L)", "Nintendo Switch Joy-Con (R)", "Switch Pro Controller"
//! are in the GameController binary, and SDL's
//! *src/joystick/apple/SDL_mfijoystick.m* tells the pads apart by them).
//!
//! # Which element is which button
//!
//! * A pair of Joy-Con and a Pro Controller ([`Kind::Nintendo`]): the
//!   framework names the face buttons as Nintendo labels them, Button A
//!   the right one (SDL maps `GCInputButtonA` to its east button for
//!   these, `has_nintendo_buttons`), so A, B, X, Y are themselves. Left
//!   and Right Shoulder are L and R, the triggers ZL and ZR, Menu is +,
//!   Options is -, Share (where there is one) Capture.
//! * Any other pad ([`Kind::Other`]: Xbox, PlayStation, MFi): Button A is
//!   the bottom face button, B the right, X the left, Y the top (Apple,
//!   *GCExtendedGamepad*), and the console's buttons are given by place:
//!   the right one is A, the bottom B, the top X, the left Y. So a game's
//!   "press A" is the right-hand button of every pad, not the one an
//!   Xbox pad labels A.
//! * A Joy-Con alone ([`Kind::JoyConLeft`], [`Kind::JoyConRight`]) is
//!   that half of the pair, held upright. \[inference\] None was
//!   connected alone here; what follows is from the joycon-keys project's
//!   *Sources/JoyConKeys/Engine/GCBackend.swift*, written against the
//!   hardware. A lone Joy-Con has no extended gamepad profile, only
//!   Button A, B, X, Y, Menu, Home (right) or Share (left), a Direction
//!   Pad that is its stick, and Left and Right Shoulder that are its rail
//!   buttons SL and SR. The framework reports it as held sideways, so the
//!   stick is turned back: upright up is +x of a right Joy-Con and -x of
//!   a left one, upright right is -y and +y. The left Joy-Con's arrow
//!   buttons come as the face button in the same place of a right one (X
//!   up, A right, B down, Y left). L, ZL, R, ZR and the stick clicks of a
//!   lone Joy-Con are not reported at all (SDL issue 6095), so its rail
//!   buttons stand in: the one nearer the top (SL on the left Joy-Con, SR
//!   on the right) is L or R, the other ZL or ZR. Pair both Joy-Con for
//!   the real ones.
//!
//! macOS takes some buttons for itself (Home opens its own overlay);
//! each element bound to such a system gesture is asked to be left to the
//! program (`preferredSystemGestureState`, as SDL does). SDL notes that a
//! fused pair's Home never shows as held all the same.
//!
//! Several pads at once are one pair of hands: a button any of them holds
//! is held, and a stick is where the pad that pushes it furthest has it.

use crate::soc::joycon::{Button, Pad, Stick};

/// The host's gamepads as the platform gives them: `HostPads`, which reads
/// each into the elements ([`Input`], [`AXES`]) this module maps.
#[cfg_attr(target_os = "macos", path = "host_pad/game_controller.rs")]
#[cfg_attr(not(target_os = "macos"), path = "host_pad/gilrs_pads.rs")]
mod backend;

pub use backend::HostPads;

/// What a host controller is, which decides what its elements mean (the
/// module's text has the sources).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A left Joy-Con alone: the left half of the pair.
    JoyConLeft,
    /// A right Joy-Con alone: the right half.
    JoyConRight,
    /// Both Joy-Con as one controller, or a Pro Controller: face buttons
    /// named as labelled.
    Nintendo,
    /// Anything else: face buttons named by place, Button A the bottom.
    Other,
}

impl Kind {
    /// From a controller's `productCategory`.
    #[cfg(any(target_os = "macos", test))]
    fn of(product_category: &str) -> Self {
        match product_category {
            "Nintendo Switch Joy-Con (L)" => Self::JoyConLeft,
            "Nintendo Switch Joy-Con (R)" => Self::JoyConRight,
            "Nintendo Switch Joy-Con (L/R)" | "Switch Pro Controller" => Self::Nintendo,
            _ => Self::Other,
        }
    }

    /// What it is to the console, for the line that says it connected.
    fn drives(self) -> &'static str {
        match self {
            Self::JoyConLeft => "the left Joy-Con",
            Self::JoyConRight => "the right Joy-Con",
            Self::Nintendo => "both Joy-Con",
            Self::Other => "both Joy-Con, A B X Y by place",
        }
    }

    /// The console's button that `input` of this kind of controller holds.
    fn button(self, input: Input) -> Option<Button> {
        use Input as I;
        Some(match (self, input) {
            (Self::Nintendo | Self::JoyConRight, I::A) => Button::A,
            (Self::Nintendo | Self::JoyConRight, I::B) => Button::B,
            (Self::Nintendo | Self::JoyConRight, I::X) => Button::X,
            (Self::Nintendo | Self::JoyConRight, I::Y) => Button::Y,
            (Self::Other, I::A) => Button::B,
            (Self::Other, I::B) => Button::A,
            (Self::Other, I::X) => Button::Y,
            (Self::Other, I::Y) => Button::X,
            (Self::JoyConLeft, I::X) => Button::UP,
            (Self::JoyConLeft, I::A) => Button::RIGHT,
            (Self::JoyConLeft, I::B) => Button::DOWN,
            (Self::JoyConLeft, I::Y) => Button::LEFT,
            // The rail buttons of a Joy-Con alone: SL and SR.
            (Self::JoyConLeft, I::LeftShoulder) => Button::L,
            (Self::JoyConLeft, I::RightShoulder) => Button::ZL,
            (Self::JoyConRight, I::RightShoulder) => Button::R,
            (Self::JoyConRight, I::LeftShoulder) => Button::ZR,
            // Its one of + and -, whichever name it comes under.
            (Self::JoyConLeft, I::Menu | I::Options) => Button::MINUS,
            (Self::JoyConRight, I::Menu | I::Options) => Button::PLUS,
            (Self::JoyConLeft, I::Share) => Button::CAPTURE,
            (Self::JoyConRight, I::Home) => Button::HOME,
            (Self::JoyConLeft, I::LeftStickButton) => Button::LEFT_STICK,
            (Self::JoyConRight, I::RightStickButton) => Button::RIGHT_STICK,
            (Self::JoyConLeft | Self::JoyConRight, _) => return None,
            (_, I::LeftShoulder) => Button::L,
            (_, I::RightShoulder) => Button::R,
            (_, I::LeftTrigger) => Button::ZL,
            (_, I::RightTrigger) => Button::ZR,
            (_, I::Menu) => Button::PLUS,
            (_, I::Options) => Button::MINUS,
            (_, I::Home) => Button::HOME,
            (_, I::Share) => Button::CAPTURE,
            (_, I::LeftStickButton) => Button::LEFT_STICK,
            (_, I::RightStickButton) => Button::RIGHT_STICK,
            (_, I::Up) => Button::UP,
            (_, I::Down) => Button::DOWN,
            (_, I::Left) => Button::LEFT,
            (_, I::Right) => Button::RIGHT,
        })
    }
}

/// A button of a controller's physical input profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Input {
    A,
    B,
    X,
    Y,
    LeftShoulder,
    RightShoulder,
    LeftTrigger,
    RightTrigger,
    Menu,
    Options,
    Home,
    Share,
    LeftStickButton,
    RightStickButton,
    Up,
    Down,
    Left,
    Right,
}

impl Input {
    const ALL: [Self; 18] = [
        Self::A,
        Self::B,
        Self::X,
        Self::Y,
        Self::LeftShoulder,
        Self::RightShoulder,
        Self::LeftTrigger,
        Self::RightTrigger,
        Self::Menu,
        Self::Options,
        Self::Home,
        Self::Share,
        Self::LeftStickButton,
        Self::RightStickButton,
        Self::Up,
        Self::Down,
        Self::Left,
        Self::Right,
    ];

    /// Its key in `GCPhysicalInputProfile.buttons`: the values of the
    /// `GCInput...` constants, and the four buttons of the direction pad
    /// as the profile lists them.
    fn name(self) -> &'static str {
        match self {
            Self::A => "Button A",
            Self::B => "Button B",
            Self::X => "Button X",
            Self::Y => "Button Y",
            Self::LeftShoulder => "Left Shoulder",
            Self::RightShoulder => "Right Shoulder",
            Self::LeftTrigger => "Left Trigger",
            Self::RightTrigger => "Right Trigger",
            Self::Menu => "Button Menu",
            Self::Options => "Button Options",
            Self::Home => "Button Home",
            Self::Share => "Button Share",
            Self::LeftStickButton => "Left Thumbstick Button",
            Self::RightStickButton => "Right Thumbstick Button",
            Self::Up => "Direction Pad Up",
            Self::Down => "Direction Pad Down",
            Self::Left => "Direction Pad Left",
            Self::Right => "Direction Pad Right",
        }
    }
}

/// The two-axis elements read, by their keys in
/// `GCPhysicalInputProfile.dpads`; a [`Reading`] has them in this order.
const AXES: [&str; 3] = ["Direction Pad", "Left Thumbstick", "Right Thumbstick"];
const DIRECTION_PAD: usize = 0;
const LEFT_THUMBSTICK: usize = 1;
const RIGHT_THUMBSTICK: usize = 2;

/// What a controller's elements read at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Reading {
    /// The buttons pressed, a bit per [`Input`] (its place in the enum).
    pressed: u32,
    /// x and y of each of [`AXES`], from -1 to 1, right and up positive.
    axes: [(f32, f32); 3],
}

impl Reading {
    fn pressed(&self, input: Input) -> bool {
        self.pressed & 1 << input as u32 != 0
    }

    /// What a controller of `kind` that reads this does to the Joy-Con.
    fn pad(&self, kind: Kind) -> Pad {
        let buttons = Input::ALL
            .into_iter()
            .filter(|&input| self.pressed(input))
            .filter_map(|input| kind.button(input))
            .fold(0, |held, button| held | button.bits());
        // A Joy-Con alone reports its stick as the direction pad of a pad
        // held sideways, the rail up: turned back upright here.
        let (x, y) = self.axes[DIRECTION_PAD];
        let mut sticks = [(0.0, 0.0); 2];
        match kind {
            Kind::JoyConLeft => sticks[Stick::Left as usize] = (y, -x),
            Kind::JoyConRight => sticks[Stick::Right as usize] = (-y, x),
            Kind::Nintendo | Kind::Other => {
                sticks = [self.axes[LEFT_THUMBSTICK], self.axes[RIGHT_THUMBSTICK]];
            }
        }
        Pad { buttons, sticks }
    }

    /// The elements away from rest by their names, for the trace.
    fn described(&self) -> String {
        let mut parts: Vec<String> = Input::ALL
            .into_iter()
            .filter(|&input| self.pressed(input))
            .map(|input| input.name().to_string())
            .collect();
        for (name, (x, y)) in AXES.into_iter().zip(self.axes) {
            if (x, y) != (0.0, 0.0) {
                parts.push(format!("{name} ({x:.2}, {y:.2})"));
            }
        }
        match parts.is_empty() {
            true => "nothing".into(),
            false => parts.join(", "),
        }
    }
}

/// `pad`, for the trace, in the words of scripts: the buttons by name and
/// where each stick is.
fn described(pad: &Pad) -> String {
    let mut parts: Vec<String> = Button::names(pad.buttons).map(String::from).collect();
    for (name, (x, y)) in ["left", "right"].into_iter().zip(pad.sticks) {
        if (x, y) != (0.0, 0.0) {
            parts.push(format!("stick {name} {x:.2} {y:.2}"));
        }
    }
    match parts.is_empty() {
        true => "nothing".into(),
        false => parts.join(", "),
    }
}

/// What two pads do together: the buttons of both, and each stick where
/// the one that pushes it further has it.
fn together(one: Pad, other: Pad) -> Pad {
    let further = |a: (f32, f32), b: (f32, f32)| {
        match a.0 * a.0 + a.1 * a.1 >= b.0 * b.0 + b.1 * b.1 {
            true => a,
            false => b,
        }
    };
    Pad {
        buttons: one.buttons | other.buttons,
        sticks: [
            further(one.sticks[0], other.sticks[0]),
            further(one.sticks[1], other.sticks[1]),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(pressed: &[Input], axes: [(f32, f32); 3]) -> Reading {
        Reading {
            pressed: pressed
                .iter()
                .fold(0, |pressed, &input| pressed | 1 << input as u32),
            axes,
        }
    }

    fn held(buttons: &[Button]) -> u32 {
        buttons.iter().fold(0, |held, button| held | button.bits())
    }

    const REST: [(f32, f32); 3] = [(0.0, 0.0); 3];

    #[test]
    fn controllers_are_told_apart_by_product_category() {
        assert_eq!(Kind::of("Nintendo Switch Joy-Con (L)"), Kind::JoyConLeft);
        assert_eq!(Kind::of("Nintendo Switch Joy-Con (R)"), Kind::JoyConRight);
        assert_eq!(Kind::of("Nintendo Switch Joy-Con (L/R)"), Kind::Nintendo);
        assert_eq!(Kind::of("Switch Pro Controller"), Kind::Nintendo);
        for other in ["Xbox One", "DualSense", "DualShock 4", "MFi"] {
            assert_eq!(Kind::of(other), Kind::Other);
        }
    }

    #[test]
    fn a_pair_of_joycon_is_the_whole_pad_as_labelled() {
        use Input as I;
        let all = reading(&Input::ALL, [(0.0, 0.0), (0.25, -1.0), (-0.5, 0.75)]);
        let pad = all.pad(Kind::Nintendo);
        // Every button there is.
        assert_eq!(Button::names(pad.buttons).count(), 18);
        assert_eq!(pad.sticks, [(0.25, -1.0), (-0.5, 0.75)]);
        for (input, button) in [
            (I::A, Button::A),
            (I::B, Button::B),
            (I::X, Button::X),
            (I::Y, Button::Y),
            (I::LeftShoulder, Button::L),
            (I::RightShoulder, Button::R),
            (I::LeftTrigger, Button::ZL),
            (I::RightTrigger, Button::ZR),
            (I::Menu, Button::PLUS),
            (I::Options, Button::MINUS),
            (I::Home, Button::HOME),
            (I::Share, Button::CAPTURE),
            (I::LeftStickButton, Button::LEFT_STICK),
            (I::RightStickButton, Button::RIGHT_STICK),
            (I::Up, Button::UP),
            (I::Down, Button::DOWN),
            (I::Left, Button::LEFT),
            (I::Right, Button::RIGHT),
        ] {
            let pad = reading(&[input], REST).pad(Kind::Nintendo);
            assert_eq!(pad.buttons, button.bits(), "{input:?}");
        }
    }

    #[test]
    fn another_pad_gives_the_face_buttons_by_place() {
        use Input as I;
        for (input, button) in [
            // Button A is the bottom one, where a Joy-Con has B.
            (I::A, Button::B),
            (I::B, Button::A),
            (I::X, Button::Y),
            (I::Y, Button::X),
            (I::LeftTrigger, Button::ZL),
            (I::Menu, Button::PLUS),
            (I::Up, Button::UP),
        ] {
            let pad = reading(&[input], REST).pad(Kind::Other);
            assert_eq!(pad.buttons, button.bits(), "{input:?}");
        }
        let pushed = reading(&[], [(0.0, 0.0), (1.0, 0.0), (0.0, -1.0)]);
        assert_eq!(pushed.pad(Kind::Other).sticks, [(1.0, 0.0), (0.0, -1.0)]);
    }

    #[test]
    fn a_left_joycon_alone_is_the_left_half_upright() {
        use Input as I;
        for (input, button) in [
            (I::X, Button::UP),
            (I::A, Button::RIGHT),
            (I::B, Button::DOWN),
            (I::Y, Button::LEFT),
            (I::LeftShoulder, Button::L),
            (I::RightShoulder, Button::ZL),
            (I::Menu, Button::MINUS),
            (I::Options, Button::MINUS),
            (I::Share, Button::CAPTURE),
            (I::LeftStickButton, Button::LEFT_STICK),
        ] {
            let pad = reading(&[input], REST).pad(Kind::JoyConLeft);
            assert_eq!(pad.buttons, button.bits(), "{input:?}");
        }
        // The stick's own directions held as buttons are not the arrows.
        let pad = reading(&[I::Up, I::Home, I::RightTrigger], REST).pad(Kind::JoyConLeft);
        assert_eq!(pad.buttons, 0);
        // Upright up is reported as -x, upright right as +y.
        let up = reading(&[], [(-1.0, 0.0), (0.0, 0.0), (0.0, 0.0)]);
        assert_eq!(up.pad(Kind::JoyConLeft).sticks, [(0.0, 1.0), (0.0, 0.0)]);
        let right = reading(&[], [(0.0, 1.0), (0.0, 0.0), (0.0, 0.0)]);
        assert_eq!(right.pad(Kind::JoyConLeft).sticks, [(1.0, 0.0), (0.0, 0.0)]);
    }

    #[test]
    fn a_right_joycon_alone_is_the_right_half_upright() {
        use Input as I;
        for (input, button) in [
            (I::A, Button::A),
            (I::B, Button::B),
            (I::X, Button::X),
            (I::Y, Button::Y),
            (I::RightShoulder, Button::R),
            (I::LeftShoulder, Button::ZR),
            (I::Menu, Button::PLUS),
            (I::Options, Button::PLUS),
            (I::Home, Button::HOME),
            (I::RightStickButton, Button::RIGHT_STICK),
        ] {
            let pad = reading(&[input], REST).pad(Kind::JoyConRight);
            assert_eq!(pad.buttons, button.bits(), "{input:?}");
        }
        // Upright up is reported as +x, upright right as -y.
        let up = reading(&[], [(1.0, 0.0), (0.0, 0.0), (0.0, 0.0)]);
        assert_eq!(up.pad(Kind::JoyConRight).sticks, [(0.0, 0.0), (0.0, 1.0)]);
        let right = reading(&[], [(0.0, -1.0), (0.0, 0.0), (0.0, 0.0)]);
        assert_eq!(right.pad(Kind::JoyConRight).sticks, [(0.0, 0.0), (1.0, 0.0)]);
    }

    #[test]
    fn two_joycon_apart_are_one_pair_of_hands() {
        let left = reading(&[Input::X], [(-0.5, 0.0), (0.0, 0.0), (0.0, 0.0)]);
        let right = reading(&[Input::X], [(0.0, -1.0), (0.0, 0.0), (0.0, 0.0)]);
        let pad = together(left.pad(Kind::JoyConLeft), right.pad(Kind::JoyConRight));
        assert_eq!(pad.buttons, held(&[Button::UP, Button::X]));
        assert_eq!(pad.sticks, [(0.0, 0.5), (1.0, 0.0)]);
        // The stick pushed further is where the stick is.
        let nudged = Pad {
            buttons: 0,
            sticks: [(0.1, 0.0), (0.0, 0.0)],
        };
        assert_eq!(together(nudged, pad).sticks, pad.sticks);
        assert_eq!(together(pad, Pad::default()), pad);
    }

    #[test]
    fn what_a_pad_does_is_described_in_the_words_of_scripts() {
        let reading = reading(
            &[Input::A, Input::LeftTrigger],
            [(0.0, 0.0), (0.0, 1.0), (0.0, 0.0)],
        );
        assert_eq!(
            reading.described(),
            "Button A, Left Trigger, Left Thumbstick (0.00, 1.00)"
        );
        assert_eq!(
            described(&reading.pad(Kind::Nintendo)),
            "a, zl, stick left 0.00 1.00"
        );
        assert_eq!(described(&Pad::default()), "nothing");
    }

}
