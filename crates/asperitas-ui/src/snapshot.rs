//! The state the display is drawn from.

use asperitas_dsp::{ResonatorControls, RESONATOR_KNOB_COUNT};
use asperitas_pod::load::Load;
use asperitas_pod::preset_gesture::PresetDisplay;
use asperitas_pod::resonator_surface::ResonatorSurface;

/// What the audio callback reports for the display.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Meters {
    /// The root in use, in hertz. Not positive before the first audio block.
    pub effective_root_hz: f32,
    /// Largest input sample since the last snapshot, full scale 1.0.
    pub input_peak: f32,
    /// The envelope follower's level, `0..1`.
    pub follower_level: f32,
    /// The processor load. `None` leaves its line off the screen.
    pub load: Option<Load>,
}

/// Everything the display needs at one moment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UiSnapshot {
    /// Real-unit values in `RESONATOR_CONTROL_PARAMS` order.
    pub(crate) values: [f32; RESONATOR_KNOB_COUNT],
    pub(crate) fine: bool,
    pub(crate) meters: Meters,
    pub(crate) slot: u8,
    pub(crate) preset: Option<PresetDisplay>,
    pub(crate) knobs: [f32; 2],
    pub(crate) held: [bool; 2],
}

impl UiSnapshot {
    /// `controls` are the ones in effect: the surface's positions for `knobs`, with any host
    /// override merged in. The surface does not see host overrides, so every shown value comes from
    /// `controls`. `knobs` are the raw readings, which differ from `controls` while a recalled value
    /// is held.
    pub fn new(
        surface: &ResonatorSurface,
        controls: &ResonatorControls,
        knobs: [f32; 2],
        meters: Meters,
    ) -> Self {
        Self {
            values: controls.values(),
            fine: surface.fine(),
            meters,
            slot: surface.preset_slot(),
            preset: surface.preset_display(),
            knobs,
            held: surface.held_knobs(),
        }
    }
}
