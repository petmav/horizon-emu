//! The host's gamepads through Apple's GameController framework (the
//! parent module's text has what it gives).

use objc2::rc::{Retained, autoreleasepool};
use objc2_foundation::NSString;
use objc2_game_controller::{
    GCController, GCControllerAxisInput, GCControllerButtonInput, GCDevice, GCSystemGestureState,
};

use super::{AXES, Input, Kind, Reading, described, together};
use crate::soc::joycon::Pad;

/// A connected controller and those of its elements that mean something.
struct Bound {
    controller: Retained<GCController>,
    name: String,
    kind: Kind,
    buttons: Vec<(Input, Retained<GCControllerButtonInput>)>,
    /// The x and y axis of each of [`AXES`] it has.
    axes: [Option<[Retained<GCControllerAxisInput>; 2]>; 3],
    /// What it last read, for the trace.
    last: Reading,
}

impl Bound {
    fn new(controller: Retained<GCController>) -> Self {
        // SAFETY: plain property reads of a live controller and its
        // profile, on the thread the framework's objects are used from.
        let (name, category, profile) = unsafe {
            (
                controller.vendorName(),
                controller.productCategory().to_string(),
                controller.physicalInputProfile(),
            )
        };
        let (named_buttons, named_axes) = unsafe { (profile.buttons(), profile.dpads()) };
        let buttons = Input::ALL
            .into_iter()
            .filter_map(|input| {
                let button = named_buttons.objectForKey(&NSString::from_str(input.name()))?;
                // What macOS does with the button itself (HOME's overlay)
                // would keep it from the console.
                unsafe {
                    if button.isBoundToSystemGesture() {
                        button.setPreferredSystemGestureState(GCSystemGestureState::Disabled);
                    }
                }
                Some((input, button))
            })
            .collect();
        let axes = AXES.map(|name| {
            let pad = named_axes.objectForKey(&NSString::from_str(name))?;
            Some(unsafe { [pad.xAxis(), pad.yAxis()] })
        });
        Self {
            controller,
            name: name.map_or_else(|| category.clone(), |name| name.to_string()),
            kind: Kind::of(&category),
            buttons,
            axes,
            last: Reading::default(),
        }
    }

    fn read(&self) -> Reading {
        // SAFETY: as in `new`; the elements belong to `controller`, kept.
        let pressed = self
            .buttons
            .iter()
            .filter(|(_, button)| unsafe { button.isPressed() })
            .fold(0, |pressed, &(input, _)| pressed | 1 << input as u32);
        let axes = [0, 1, 2].map(|index| match &self.axes[index] {
            Some([x, y]) => unsafe { (x.value(), y.value()) },
            None => (0.0, 0.0),
        });
        Reading { pressed, axes }
    }

    /// The names of the elements read, for the trace.
    fn elements(&self) -> String {
        let buttons = self.buttons.iter().map(|(input, _)| input.name());
        let axes = AXES
            .into_iter()
            .zip(&self.axes)
            .filter_map(|(name, axes)| axes.as_ref().map(|_| name));
        buttons.chain(axes).collect::<Vec<_>>().join(", ")
    }
}

/// The host's gamepads, as [`HostPads::poll`] last found them. It belongs
/// to the main thread, whose run loop the framework finds controllers on
/// (the module's text): the thread of the emulator's window.
pub struct HostPads {
    bound: Vec<Bound>,
    /// Whether each change of what a controller reads is told.
    trace: bool,
}

impl HostPads {
    /// With `trace`, [`HostPads::poll`] tells what each controller reads
    /// and what that does, whenever it changes.
    pub fn new(trace: bool) -> Self {
        Self {
            bound: Vec::new(),
            trace,
        }
    }

    /// What the connected pads do to the Joy-Con now; nothing without
    /// one, and nothing unless `plays`: whether they are the console's to
    /// be played with at the moment, which is for the caller's window to
    /// say (the one in front is played, as with its keys), the framework
    /// being told to pass input on wherever the program is. `tell` is
    /// given a line for each pad that came or went since the last call (a
    /// pad that went has let go of everything).
    pub fn poll(&mut self, plays: bool, mut tell: impl FnMut(String)) -> Pad {
        autoreleasepool(|_| {
            // SAFETY: a class property, read on the main thread.
            let controllers = unsafe { GCController::controllers() };
            let same = |bound: &Bound, controller: &GCController| {
                std::ptr::eq(Retained::as_ptr(&bound.controller), controller)
            };
            if controllers.len() != self.bound.len()
                || !controllers
                    .iter()
                    .zip(&self.bound)
                    .all(|(controller, bound)| same(bound, &controller))
            {
                self.rebind(controllers.iter(), &mut tell);
            }
            let mut pad = Pad::default();
            for bound in &mut self.bound {
                let reading = bound.read();
                let does = match plays {
                    true => reading.pad(bound.kind),
                    false => Pad::default(),
                };
                if self.trace && reading != bound.last {
                    let does = match plays {
                        true => described(&does),
                        false => "left alone".into(),
                    };
                    tell(format!(
                        "host gamepad: {}: {} => {does}",
                        bound.name,
                        reading.described()
                    ));
                }
                bound.last = reading;
                pad = together(pad, does);
            }
            pad
        })
    }

    /// Takes `controllers` as the pads connected, keeping those known.
    fn rebind(
        &mut self,
        controllers: impl Iterator<Item = Retained<GCController>>,
        tell: &mut impl FnMut(String),
    ) {
        let mut known = std::mem::take(&mut self.bound);
        if known.is_empty() {
            // Input reaches the program while another application is in
            // front as well, so that whether a pad drives the console is
            // for the caller's window to say, as with its keys. Set once a
            // controller is there: SDL found macOS 12.3 to crash on this
            // before the first one connected (its commit d1a3981).
            if objc2::available!(macos = 11.3) {
                unsafe { GCController::setShouldMonitorBackgroundEvents(true) };
            }
        }
        for controller in controllers {
            let place = known
                .iter()
                .position(|bound| std::ptr::eq(Retained::as_ptr(&bound.controller), &*controller));
            let bound = match place {
                Some(place) => known.swap_remove(place),
                None => {
                    let bound = Bound::new(controller);
                    tell(format!(
                        "host gamepad: {} connected, drives {}",
                        bound.name,
                        bound.kind.drives()
                    ));
                    if self.trace {
                        tell(format!(
                            "host gamepad: {}: reads {}",
                            bound.name,
                            bound.elements()
                        ));
                    }
                    bound
                }
            };
            self.bound.push(bound);
        }
        for gone in known {
            tell(format!("host gamepad: {} disconnected", gone.name));
        }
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

    /// The framework's own controller object, of the kind a program makes
    /// to replay input (`controllerWithExtendedGamepad`), is bound and
    /// read as a connected one is: its elements are found under the names
    /// used here.
    #[test]
    fn a_controller_of_the_framework_is_bound_and_read() {
        // SAFETY: a snapshot controller of this test's own, whose
        // elements take the values set.
        let controller = unsafe { GCController::controllerWithExtendedGamepad() };
        let bound = Bound::new(controller);
        assert_eq!(bound.kind, Kind::Other);
        let has = |input: Input| bound.buttons.iter().any(|&(bound, _)| bound == input);
        for input in [
            Input::A,
            Input::B,
            Input::X,
            Input::Y,
            Input::LeftShoulder,
            Input::RightShoulder,
            Input::LeftTrigger,
            Input::RightTrigger,
            Input::Up,
            Input::Down,
            Input::Left,
            Input::Right,
        ] {
            assert!(has(input), "{input:?} of {}", bound.elements());
        }
        assert!(
            bound.axes.iter().all(Option::is_some),
            "{}",
            bound.elements()
        );
        assert_eq!(bound.read(), Reading::default());
        let profile = unsafe { bound.controller.physicalInputProfile() };
        let (buttons, sticks) = unsafe { (profile.buttons(), profile.dpads()) };
        let (a, stick) = (
            buttons
                .objectForKey(&NSString::from_str("Button A"))
                .unwrap(),
            sticks
                .objectForKey(&NSString::from_str("Left Thumbstick"))
                .unwrap(),
        );
        unsafe {
            a.setValue(1.0);
            stick.setValueForXAxis_yAxis(-1.0, 0.5);
        }
        let read = bound.read();
        assert_eq!(
            read,
            Reading {
                pressed: 1 << Input::A as u32,
                axes: [(0.0, 0.0), (-1.0, 0.5), (0.0, 0.0)],
            }
        );
        assert_eq!(
            read.pad(bound.kind),
            Pad {
                buttons: Button::B.bits(),
                sticks: [(-1.0, 0.5), (0.0, 0.0)],
            }
        );
    }
}
