//! The host's handle on the effect stage that follows the generator. Compiled on every build, not
//! only `stim-excerpt`: the sine, sweep and pulse builds run the same stage.
//!
//! `CTL FX f=<2 hex> v=<4 hex>` selects the effect stage that follows the generator: f 00 bypass (the
//! default), 01 the `asperitas_dsp::Asperitas` patch, the same filter-then-gain chain `main` runs, at
//! its default knob positions (filter open, 0 dB), 02 the `asperitas_dsp::Resonator` bank at its
//! default control positions, 03 the pedal drone (`asperitas_dsp::PedalDrone`) at its default controls,
//! in builds with the feature `drone` only (see `drone_fx`). v is accepted for wire stability and ignored.
//! Bypass touches no sample, so default captures are bit-exact with the bare generator. The
//! effect runs after `take_block`, so EXCPLAY's CRC still describes the raw stored samples.
//! The pass is held until the capture's first callback, which is `ARM_DELAY_MS` after audio starts,
//! so the control must arrive in that window; it is refused with `busy` once a capture is armed.
//! `select_fx` publishes under a critical section and the callback picks it up at the next block.
//!
//! `CTL SET k=<2 hex> v=<4 hex>` / `CTL REL k=<2 hex>` override a knob of the selected stage: patch
//! knob 0 (filter cutoff) or 1 (output gain); resonator knobs 0 to 12 in `ResonatorControls` order (root, structure, damping, spread,
//! excitation preset, follower depth, walk depth, follower attack, follower release, walk rate,
//! root source, root offset semitones, root offset cents); pedal drone knobs 0 to 9 in
//! `PEDAL_DRONE_PARAMS` order (level, cutoff, resonance, the pedal, attack, release, detune, saw, decay,
//! sustain), through `host_control`'s override table, the one the shipped firmware uses. Unlike `FX` it is accepted while a capture is armed, so `asperitas-rig`'s override sweep
//! moves the effect mid-capture. Each callback merges the overrides over the patch's default knob
//! positions (the "pot reading") and calls `ReplayFx::set_knobs`, which acts only when the merged
//! positions changed; the override therefore enters UPSTREAM of the effect's smoothing, exactly where
//! `main` applies it. Releasing returns a knob to its default. Bypass ignores both, and a patch
//! ignores ids 2 and up. Knob ids of 13 or more get `bad-knob`.
//!
//! Feature `unsmoothed-params` builds the effect without smoothing (`ReplayFx::new_unsmoothed`): the
//! parameters step on the next sample. Deliberately click-prone, for proving the discontinuity
//! detector sees steps; the default build keeps the shipped smoothing. The pedal drone always smooths.
//!
//! Callback cost: when nothing changes, one critical section around a two-element copy plus a
//! compare, a few tens of cycles. While a value moves, one `set_controls` per block re-derives the
//! patch parameters (a `powf` for gain, a `powf` and `expf` for the filter), or one `set_params`
//! retunes the resonator's eight voices. The resonator's state lives inside the chain, which the
//! rig keeps in a static; nothing is allocated.

use asperitas_dsp::processor::{Frame, Processor};
use asperitas_stimulus::fx_chain::FxChain;
use core::cell::Cell;
use core::sync::atomic::{AtomicU32, Ordering};
use cortex_m::interrupt::Mutex;

/// The pending effect selection `(kind code, value)` and a counter the callback compares with the
/// one it last applied, so the common case is a single relaxed atomic load.
static FX_REQUEST: Mutex<Cell<(u8, u16)>> = Mutex::new(Cell::new((0, 0)));
static FX_GENERATION: AtomicU32 = AtomicU32::new(0);

/// Request effect `code` at `value`. `false` for an unknown code, changing nothing.
#[cfg(feature = "log-usb")]
pub fn select_fx(code: u8, value: u16) -> bool {
    if asperitas_stimulus::replay_fx::FxKind::from_code(code).is_none() {
        return false;
    }
    cortex_m::interrupt::free(|cs| FX_REQUEST.borrow(cs).set((code, value)));
    FX_GENERATION.fetch_add(1, Ordering::Release);
    true
}

/// What the callback keeps between blocks to serve this module.
pub struct FxState {
    /// The generation last applied.
    seen: u32,
    #[cfg(feature = "drone")]
    drone: crate::drone_fx::DroneFx,
}

impl FxState {
    pub fn new(#[cfg(feature = "drone")] drone: crate::drone_fx::DroneFx) -> Self {
        Self {
            seen: 0,
            #[cfg(feature = "drone")]
            drone,
        }
    }
}

/// Render one block: the generator, then the effect, applying a pending `FX` first.
///
/// The callback's cost beyond the bare
/// generator is one relaxed atomic load in bypass; with the patch selected it adds 32 effect
/// ticks per block. No await, no flash access, no allocation; the
/// critical sections are a handful of cycles and only run when a request is pending or an
/// effect is selected.
pub fn render<G: Processor>(chain: &mut FxChain<G>, state: &mut FxState, block: &mut [Frame]) {
    let generation = FX_GENERATION.load(Ordering::Acquire);
    if generation != state.seen {
        state.seen = generation;
        let (code, value) = cortex_m::interrupt::free(|cs| FX_REQUEST.borrow(cs).get());
        chain.select(code, value);
        #[cfg(feature = "drone")]
        state.drone.discard();
    }
    // Upstream of smoothing, as `main` does.
    let merge = asperitas_firmware::host_control::merge_in_place;
    #[cfg(not(feature = "drone"))]
    chain.process_block_with(block, merge);
    #[cfg(feature = "drone")]
    {
        chain.process_block_with_drone(block, merge, |drone, frames| {
            state.drone.process(drone, frames)
        });
        state.drone.end_block();
    }
}
