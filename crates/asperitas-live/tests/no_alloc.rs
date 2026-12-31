//! The render path allocates nothing: a counting allocator wraps a render call.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;

use asperitas_dsp::asperitas::Controls;
use asperitas_dsp::drone_echo::DroneEchoControls;
use asperitas_dsp::pedal_drone::PedalDroneControls;
use asperitas_dsp::resonator_controls::ResonatorControls;
use asperitas_live::errors::{Direction, StreamErrors};
use asperitas_live::{ControlSlot, EffectKind, Engine, LoopSource, Source};
use cpal::ErrorKind;

struct Counting;

thread_local! {
    static ALLOCS: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = ALLOCS.try_with(|c| c.set(c.get() + 1));
        System.alloc(layout)
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let _ = ALLOCS.try_with(|c| c.set(c.get() + 1));
        System.realloc(ptr, layout, new_size)
    }
}

#[global_allocator]
static A: Counting = Counting;

#[test]
fn render_does_not_allocate() {
    let slot = Arc::new(ControlSlot::new(&Controls::default()));
    let clip: Vec<[f32; 2]> = (0..300).map(|i| [i as f32 * 1e-3; 2]).collect();
    let mut looped = Engine::new(Source::Loop(LoopSource::new(clip)), slot.clone());
    let mut live = Engine::new(Source::External, slot.clone());
    let input = vec![[0.1f32; 2]; 513];
    let mut out = vec![[0.0f32; 2]; 513];

    let before = ALLOCS.with(|c| c.get());
    for _ in 0..50 {
        slot.write(&Controls { knobs: [0.3, 0.6] });
        looped.render(&[], &mut out);
        live.render(&input, &mut out);
    }
    assert_eq!(ALLOCS.with(|c| c.get()), before);
}

/// A pitched, decaying-and-returning tone, so the tracker has something to analyse.
fn pitched(len: usize) -> Vec<[f32; 2]> {
    (0..len)
        .map(|i| {
            let t = i as f32 / 48_000.0;
            let env = 0.3 + 0.2 * (t * 7.0).sin();
            let v = env * (std::f32::consts::TAU * 220.0 * t).sin();
            [v, 0.9 * v]
        })
        .collect()
}

#[test]
fn resonator_render_does_not_allocate() {
    let slot = Arc::new(ControlSlot::new(&ResonatorControls::default()));
    // 48_000 frames: the tracker analyses throughout, and the loop wraps many times.
    let mut looped = Engine::with_effect(
        EffectKind::Resonator,
        Source::Loop(LoopSource::new(pitched(4_800))),
        slot.clone(),
    );
    let mut live = Engine::with_effect(EffectKind::Resonator, Source::External, slot.clone());
    let input = pitched(513);
    let mut out = vec![[0.0f32; 2]; 513];

    let before = ALLOCS.with(|c| c.get());
    for i in 0..100 {
        // Every control moves: the preset through all its settings, the modulation depths, rates
        // and offsets, and the root source switching between manual and tracked.
        let preset = (i % 3) as f32 / 2.0;
        let sweep = (i % 10) as f32 / 10.0;
        let mut controls = ResonatorControls::default();
        controls.positions[..5].copy_from_slice(&[0.3 + 0.005 * i as f32, 0.6, 0.4, 0.8, preset]);
        controls.positions[5..].copy_from_slice(&[
            0.2 + sweep * 0.7,
            0.8 - sweep * 0.5,
            sweep,
            1.0 - sweep,
            sweep,
            (i % 2) as f32,
            sweep,
            1.0 - sweep,
        ]);
        slot.write(&controls);
        looped.render(&[], &mut out);
        live.render(&input, &mut out);
    }
    assert_eq!(ALLOCS.with(|c| c.get()), before);
}

/// Notes that start and stop, so onsets are found and windows analysed, under a moving pedal.
#[test]
fn pedal_drone_render_does_not_allocate() {
    let slot = Arc::new(ControlSlot::new(&PedalDroneControls::default()));
    let mut clip = pitched(24_000);
    clip.extend(vec![[0.0; 2]; 9_600]);
    let mut looped = Engine::with_effect(
        EffectKind::PedalDrone,
        Source::Loop(LoopSource::new(clip.clone())),
        slot.clone(),
    );
    let mut live = Engine::with_effect(EffectKind::PedalDrone, Source::External, slot.clone());
    let mut out = vec![[0.0f32; 2]; 480];
    let mut pad_heard = false;

    let before = ALLOCS.with(|c| c.get());
    for (i, input) in clip.chunks(480).cycle().take(400).enumerate() {
        let mut controls = PedalDroneControls::default();
        controls.positions[1] = (i % 10) as f32 / 10.0;
        controls.positions[3] = f32::from(u8::from(i % 60 >= 30));
        slot.write(&controls);
        looped.render(&[], &mut out);
        live.render(input, &mut out);
        pad_heard |= out[0] != input[0];
    }
    assert_eq!(ALLOCS.with(|c| c.get()), before);
    assert!(pad_heard);
}

/// As the pedal drone, with the echo beside it changing length and switched off and on.
#[test]
fn drone_echo_render_does_not_allocate() {
    let slot = Arc::new(ControlSlot::new(&DroneEchoControls::default()));
    let mut clip = pitched(24_000);
    clip.extend(vec![[0.0; 2]; 9_600]);
    let mut looped = Engine::with_effect(
        EffectKind::DroneEcho,
        Source::Loop(LoopSource::new(clip.clone())),
        slot.clone(),
    );
    let mut live = Engine::with_effect(EffectKind::DroneEcho, Source::External, slot.clone());
    let mut out = vec![[0.0f32; 2]; 480];
    let (mut echo_heard, mut pad_heard) = (false, false);

    let before = ALLOCS.with(|c| c.get());
    for (i, input) in clip.chunks(480).cycle().take(400).enumerate() {
        let mut controls = DroneEchoControls::default();
        // Both, then the pad alone once the echoes are over, then both.
        controls.positions[3] = f32::from(u8::from(i % 60 >= 30));
        controls.positions[10] = f32::from(u8::from(!(100..300).contains(&i)));
        controls.positions[12] = (i % 7) as f32 / 10.0;
        slot.write(&controls);
        looped.render(&[], &mut out);
        live.render(input, &mut out);
        let sounds = out[0] != input[0];
        echo_heard |= sounds && i < 100;
        pad_heard |= sounds && (270..300).contains(&i);
    }
    assert_eq!(ALLOCS.with(|c| c.get()), before);
    assert!(echo_heard && pad_heard);
}

/// The error callback runs on the real-time thread for an overload.
#[test]
fn recording_a_stream_error_does_not_allocate() {
    let errors = StreamErrors::default();

    let before = ALLOCS.with(|c| c.get());
    errors.record(Direction::Output, ErrorKind::Xrun);
    errors.record(Direction::Output, ErrorKind::DeviceChanged);
    errors.record(Direction::Input, ErrorKind::DeviceNotAvailable);
    errors.oversize_buffer(9000, 4096);
    assert_eq!(ALLOCS.with(|c| c.get()), before);
    assert_eq!(errors.stream_errors(), 2);
}
