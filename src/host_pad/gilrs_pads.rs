//! The host's gamepads through gilrs (Windows.Gaming.Input on Windows,
//! evdev on Linux), where there is no GameController framework.
//!
//! gilrs names buttons by place (South, East, ...), from the platform's
//! layout or SDL's controller database; the parent module's elements are
//! named as GameController names them, by label on Nintendo's pads and by
//! place on others, so the face buttons are turned into those names by
//! the pad's kind. Nintendo's pads are told apart by USB vendor and
//! product ID.
//!
//! What differs from macOS:
//!
//! * Two Joy-Con are two pads here, each its half: nothing fuses them.
//! * gilrs has no name for the Capture button, which is not to be had.
//! * \[assumption, no hardware tried\] A Joy-Con alone is reported as
//!   macOS reports it (held sideways, the rail up, its stick the
//!   direction pad or else the left stick), and pads follow gilrs'
//!   positional names.
//! * On Windows, Windows.Gaming.Input gives input only to a process whose
//!   window has the focus: the emulator's, when it is the one played.

use ::gilrs::{Axis, Button as Place, Gamepad, GamepadId, Gilrs};

use super::{Input, Kind, Reading, described, together};
use crate::soc::joycon::Pad;

/// Nintendo's USB vendor ID.
const NINTENDO: u16 = 0x057E;

/// What a controller of these USB IDs is.
fn kind(vendor: Option<u16>, product: Option<u16>) -> Kind {
    match (vendor, product) {
        (Some(NINTENDO), Some(0x2006)) => Kind::JoyConLeft,
        (Some(NINTENDO), Some(0x2007)) => Kind::JoyConRight,
        // The Pro Controller, and the grip holding both Joy-Con.
        (Some(NINTENDO), Some(0x2009 | 0x200E)) => Kind::Nintendo,
        _ => Kind::Other,
    }
}

/// The element a controller of `kind` has at `place`.
fn element(kind: Kind, place: Place) -> Option<Input> {
    // Every pad but the unknown ones has Nintendo's labels: A on the
    // right, B at the bottom, X on top, Y on the left.
    let labelled = kind != Kind::Other;
    Some(match place {
        Place::South if labelled => Input::B,
        Place::East if labelled => Input::A,
        Place::West if labelled => Input::Y,
        Place::North if labelled => Input::X,
        Place::South => Input::A,
        Place::East => Input::B,
        Place::West => Input::X,
        Place::North => Input::Y,
        // gilrs' "triggers" are the shoulder buttons, its second triggers
        // the triggers.
        Place::LeftTrigger => Input::LeftShoulder,
        Place::RightTrigger => Input::RightShoulder,
        Place::LeftTrigger2 => Input::LeftTrigger,
        Place::RightTrigger2 => Input::RightTrigger,
        Place::Start => Input::Menu,
        Place::Select => Input::Options,
        Place::Mode => Input::Home,
        Place::LeftThumb => Input::LeftStickButton,
        Place::RightThumb => Input::RightStickButton,
        Place::DPadUp => Input::Up,
        Place::DPadDown => Input::Down,
        Place::DPadLeft => Input::Left,
        Place::DPadRight => Input::Right,
        Place::C | Place::Z | Place::Unknown => return None,
    })
}

/// Every place read.
const PLACES: [Place; 17] = [
    Place::South,
    Place::East,
    Place::West,
    Place::North,
    Place::LeftTrigger,
    Place::RightTrigger,
    Place::LeftTrigger2,
    Place::RightTrigger2,
    Place::Start,
    Place::Select,
    Place::Mode,
    Place::LeftThumb,
    Place::RightThumb,
    Place::DPadUp,
    Place::DPadDown,
    Place::DPadLeft,
    Place::DPadRight,
];

/// The reading of a controller of `kind` whose buttons `pressed` tells
/// and whose sticks are at `left` and `right` (right and up positive).
fn reading(
    kind: Kind,
    pressed: impl Fn(Place) -> bool,
    left: (f32, f32),
    right: (f32, f32),
) -> Reading {
    let pressed_elements = PLACES
        .into_iter()
        .filter(|&place| pressed(place))
        .filter_map(|place| element(kind, place))
        .fold(0, |bits, input| bits | 1 << input as u32);
    let direction = |positive: Place, negative: Place| {
        f32::from(i8::from(pressed(positive)) - i8::from(pressed(negative)))
    };
    let mut direction_pad = (
        direction(Place::DPadRight, Place::DPadLeft),
        direction(Place::DPadUp, Place::DPadDown),
    );
    // A Joy-Con alone has one stick, which the mapping takes from the
    // direction pad.
    if matches!(kind, Kind::JoyConLeft | Kind::JoyConRight) && direction_pad == (0.0, 0.0) {
        direction_pad = left;
    }
    Reading {
        pressed: pressed_elements,
        axes: [direction_pad, left, right],
    }
}

fn read(gamepad: Gamepad<'_>, kind: Kind) -> Reading {
    let stick = |x: Axis, y: Axis| (gamepad.value(x), gamepad.value(y));
    reading(
        kind,
        |place| gamepad.is_pressed(place),
        stick(Axis::LeftStickX, Axis::LeftStickY),
        stick(Axis::RightStickX, Axis::RightStickY),
    )
}

/// A connected controller.
struct Bound {
    id: GamepadId,
    name: String,
    kind: Kind,
    /// What it last read, for the trace.
    last: Reading,
}

/// The host's gamepads, as [`HostPads::poll`] last found them. It belongs
/// to the thread of the emulator's window.
pub struct HostPads {
    /// Opened by the first poll, which can say why it failed.
    gilrs: Option<Result<Gilrs, ()>>,
    bound: Vec<Bound>,
    /// Whether each change of what a controller reads is told.
    trace: bool,
}

impl HostPads {
    /// With `trace`, [`HostPads::poll`] tells what each controller reads
    /// and what that does, whenever it changes.
    pub fn new(trace: bool) -> Self {
        Self {
            gilrs: None,
            bound: Vec::new(),
            trace,
        }
    }

    /// What the connected pads do to the Joy-Con now; nothing without
    /// one, and nothing unless `plays`: whether they are the console's to
    /// be played with at the moment, which is for the caller's window to
    /// say (the one in front is played, as with its keys). `tell` is
    /// given a line for each pad that came or went since the last call (a
    /// pad that went has let go of everything).
    pub fn poll(&mut self, plays: bool, mut tell: impl FnMut(String)) -> Pad {
        let gilrs = self.gilrs.get_or_insert_with(|| {
            Gilrs::new().map_err(|error| tell(format!("host gamepad: none to be read: {error}")))
        });
        let Ok(gilrs) = gilrs else {
            return Pad::default();
        };
        // The pads' state advances as their events are taken.
        while gilrs.next_event().is_some() {}
        self.bound.retain(|bound| {
            let here = gilrs.connected_gamepad(bound.id).is_some();
            if !here {
                tell(format!("host gamepad: {} disconnected", bound.name));
            }
            here
        });
        let mut pad = Pad::default();
        for (id, gamepad) in gilrs.gamepads() {
            let place = match self.bound.iter().position(|bound| bound.id == id) {
                Some(place) => place,
                None => {
                    let kind = kind(gamepad.vendor_id(), gamepad.product_id());
                    let name = gamepad.name().to_string();
                    tell(format!(
                        "host gamepad: {name} connected, drives {}",
                        kind.drives()
                    ));
                    self.bound.push(Bound {
                        id,
                        name,
                        kind,
                        last: Reading::default(),
                    });
                    self.bound.len() - 1
                }
            };
            let bound = &mut self.bound[place];
            let now = read(gamepad, bound.kind);
            let does = match plays {
                true => now.pad(bound.kind),
                false => Pad::default(),
            };
            if self.trace && now != bound.last {
                let did = match plays {
                    true => described(&does),
                    false => "left alone".into(),
                };
                tell(format!(
                    "host gamepad: {}: {} => {did}",
                    bound.name,
                    now.described()
                ));
            }
            bound.last = now;
            pad = together(pad, does);
        }
        pad
    }

    /// The names of the pads connected, as last polled.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.bound.iter().map(|bound| bound.name.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::soc::joycon::Button;

    #[test]
    fn nintendo_pads_are_told_apart_by_usb_ids() {
        assert_eq!(kind(Some(0x057E), Some(0x2006)), Kind::JoyConLeft);
        assert_eq!(kind(Some(0x057E), Some(0x2007)), Kind::JoyConRight);
        assert_eq!(kind(Some(0x057E), Some(0x2009)), Kind::Nintendo);
        assert_eq!(kind(Some(0x045E), Some(0x02FD)), Kind::Other);
        assert_eq!(kind(None, None), Kind::Other);
    }

    /// The console's button is the one in the same place, whatever the
    /// pad labels it.
    #[test]
    fn face_buttons_keep_their_place() {
        for kind in [Kind::Nintendo, Kind::Other] {
            for (place, button) in [
                (Place::East, Button::A),
                (Place::South, Button::B),
                (Place::North, Button::X),
                (Place::West, Button::Y),
                (Place::LeftTrigger, Button::L),
                (Place::LeftTrigger2, Button::ZL),
                (Place::RightTrigger, Button::R),
                (Place::RightTrigger2, Button::ZR),
                (Place::Start, Button::PLUS),
                (Place::Select, Button::MINUS),
                (Place::Mode, Button::HOME),
                (Place::DPadLeft, Button::LEFT),
            ] {
                let pad = reading(kind, |at| at == place, (0.0, 0.0), (0.0, 0.0)).pad(kind);
                assert_eq!(pad.buttons, button.bits(), "{kind:?} {place:?}");
            }
        }
    }

    #[test]
    fn sticks_and_the_lone_joycons_stick() {
        let pad = reading(Kind::Other, |_| false, (1.0, 0.0), (0.0, -1.0)).pad(Kind::Other);
        assert_eq!(pad.sticks, [(1.0, 0.0), (0.0, -1.0)]);
        // Held sideways, up is -x of a left Joy-Con.
        let pad =
            reading(Kind::JoyConLeft, |_| false, (-1.0, 0.0), (0.0, 0.0)).pad(Kind::JoyConLeft);
        assert_eq!(pad.sticks, [(0.0, 1.0), (0.0, 0.0)]);
    }
}
