#![cfg_attr(not(feature = "std"), no_std)]

pub mod asperitas;
#[cfg(feature = "std")]
pub mod automation;
#[cfg(feature = "chord")]
pub mod chord;
#[cfg(feature = "drone")]
pub mod drone;
#[cfg(all(feature = "echo", feature = "pedal-drone"))]
pub mod drone_echo;
#[cfg(feature = "echo")]
pub mod echo;
pub mod envelope;
pub mod excitation;
pub mod filter;
pub mod gain;
mod math;
pub mod modulated_resonator;
pub mod param;
pub mod pcm;
#[cfg(feature = "pedal-drone")]
pub mod pedal_drone;
#[cfg(feature = "pitch")]
pub mod pitch;
pub mod processor;
pub mod random_walk;
pub mod resonator;
pub mod resonator_bank;
pub mod resonator_controls;
#[cfg(feature = "echo")]
pub mod reverb;
#[cfg(feature = "pedal-drone")]
pub mod root_capture;
pub mod root_follow;
mod smooth;
#[cfg(feature = "pitch")]
pub mod tracked_resonator;

pub use asperitas::{Asperitas, Controls, ASPERITAS_PARAMS, KNOB_COUNT};
#[cfg(feature = "chord")]
pub use chord::{
    chord_root, ChordEstimate, ChordQuality, Decimator, CHORD_DECIMATION, CHORD_WINDOW,
};
#[cfg(feature = "drone")]
pub use drone::{Drone, DroneControls, DroneParams, DRONE_KNOB_COUNT, DRONE_PARAMS};
#[cfg(all(feature = "echo", feature = "pedal-drone"))]
pub use drone_echo::{
    add_echo_and_reverb, DroneEcho, DroneEchoControls, DRONE_ECHO_KNOB_COUNT, DRONE_ECHO_PARAMS,
};
#[cfg(feature = "echo")]
pub use echo::{Echo, EchoControls, ECHO_BUFFER_SAMPLES, ECHO_KNOB_COUNT, ECHO_PARAMS};
pub use envelope::{EnvelopeFollower, EnvelopeParams, ENVELOPE_PARAMS};
pub use excitation::{Excitation, ExcitationParams, EXCITATION_PARAMS, EXCITATION_PRESETS};
pub use filter::{FilterParams, OnePoleLowPass, FILTER_PARAMS};
pub use gain::{Gain, GainParams, GAIN_PARAMS};
pub use modulated_resonator::{
    ModulatedResonator, ModulationParams, Polarity, Route, Source, Target, MODULATION_ROUTES,
    MODULATION_WALK_SEED, ROOT_CENTS_SPAN,
};
pub use param::{ParamSpec, Taper};
#[cfg(feature = "pedal-drone")]
pub use pedal_drone::{
    PedalDrone, PedalDroneControls, PedalState, PEDAL_DRONE_KNOB_COUNT, PEDAL_DRONE_PARAMS,
};
#[cfg(feature = "pitch")]
pub use pitch::{PitchParams, PitchTracker, PITCH_HOP, PITCH_PARAMS};
pub use processor::{Frame, Processor};
pub use random_walk::{RandomWalk, RandomWalkParams, RANDOM_WALK_PARAMS};
pub use resonator::{ResonatorVoice, ResonatorVoiceParams, RESONATOR_VOICE_PARAMS};
pub use resonator_bank::{Resonator, ResonatorParams, BANK_GAIN, RESONATOR_PARAMS, VOICE_COUNT};
pub use resonator_controls::{
    ResonatorControls, ResonatorControlsError, RESONATOR_CONTROL_PARAMS, RESONATOR_KNOB_COUNT,
};
#[cfg(feature = "echo")]
pub use reverb::{Reverb, ReverbControls, REVERB_BUFFER_SAMPLES, REVERB_KNOB_COUNT, REVERB_PARAMS};
#[cfg(feature = "pedal-drone")]
pub use root_capture::{CapturedRoot, RootAnswer, RootCapture, RootJob, RootSource};
pub use root_follow::{
    RootFollow, RootFollowParams, CONFIDENCE_THRESHOLD, GLIDE_MS, LOW_CONFIDENCE_HOLDS,
    ROOT_FOLLOW_PARAMS, SNAP_SEMITONES,
};
#[cfg(feature = "pitch")]
pub use tracked_resonator::{Trace, TrackedResonator};
