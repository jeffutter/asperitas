//! Knob names and real-unit values for the rig's control paths.
//!
//! The wire carries a knob id and a normalised level. A person drives a stage by the parameter's
//! name (`root_hz`, `damping`, `cutoff_hz`) and its real unit, exactly as `asperitas-cli process
//! --params` and an automation file do, so this module is the one place the rig turns those into
//! an id and a level. The name tables and the unit translation are `asperitas-dsp`'s
//! ([`ControlSurface`]); nothing here duplicates a range or a taper.
//!
//! Wire codes of the stages are `asperitas_stimulus::replay_fx::FxKind::from_code`'s: 0 bypass,
//! 1 patch, 2 resonator, 3 pedal drone. A key may belong to several stages (`cutoff_hz` is the patch's
//! and the drone's): the selected stage's comes first, and with none selected the lowest code's. Every refusal is a [`ControlError::Usage`] that names the key or id, so
//! a bad value never reaches the port.

use asperitas_dsp::asperitas::Controls;
use asperitas_dsp::automation::ControlSurface;
use asperitas_dsp::param::ParamSpec;
use asperitas_dsp::pedal_drone::PedalDroneControls;
use asperitas_dsp::resonator_controls::ResonatorControls;

use crate::control::ControlError;

/// Stage code of the patch.
pub const FX_PATCH: u8 = 1;
/// Stage code of the resonator.
pub const FX_RESONATOR: u8 = 2;

/// Stage code of the pedal drone. Only a rig built with the firmware feature `drone` has it.
pub const FX_PEDAL_DRONE: u8 = 3;

/// The knob table of stage `fx_f`; `None` for bypass or a code the rig does not know.
fn params(fx_f: u8) -> Option<&'static [ParamSpec]> {
    match fx_f {
        FX_PATCH => Some(Controls::PARAMS),
        FX_RESONATOR => Some(ResonatorControls::PARAMS),
        FX_PEDAL_DRONE => Some(PedalDroneControls::PARAMS),
        _ => None,
    }
}

/// The knob id `key` names, and the code of the stage whose knob it is: `fx_f`'s if it has one,
/// otherwise the first stage's that does.
fn lookup(key: &str, fx_f: Option<u8>) -> Result<(u8, u8), ControlError> {
    let all = [FX_PATCH, FX_RESONATOR, FX_PEDAL_DRONE];
    fx_f.into_iter()
        .chain(all)
        .find_map(|stage| {
            let i = params(stage)?.iter().position(|spec| spec.name == key)?;
            Some((i as u8, stage))
        })
        .ok_or_else(|| {
            let names = |stage| {
                let specs = params(stage).unwrap_or_default();
                specs.iter().map(|s| s.name).collect::<Vec<_>>().join(", ")
            };
            ControlError::Usage(format!(
                "unknown knob '{key}': use a patch key ({}), a resonator key ({}) or a pedal drone key ({})",
                names(FX_PATCH),
                names(FX_RESONATOR),
                names(FX_PEDAL_DRONE)
            ))
        })
}

/// How many knob ids stage `fx_f` has; `None` for bypass or a code the rig does not know.
pub fn knob_count(fx_f: u8) -> Option<usize> {
    params(fx_f).map(<[_]>::len)
}

/// Refuse a knob id the selected stage does not have. Bypass and unknown stage codes are left to
/// the device, as before.
pub fn check_knob_for_stage(fx_f: u8, knob: u8) -> Result<(), ControlError> {
    match knob_count(fx_f) {
        Some(n) if usize::from(knob) >= n => Err(ControlError::Usage(format!(
            "knob {knob} does not exist on effect {fx_f} (ids 0..={})",
            n - 1
        ))),
        _ => Ok(()),
    }
}

/// Resolve `--knob`: a decimal id, or a parameter name. With `fx_f` the name must belong to that
/// stage; without one (a bare override, which selects no stage) a name of any stage is taken.
pub fn resolve_knob(arg: &str, fx_f: Option<u8>) -> Result<u8, ControlError> {
    if let Ok(id) = arg.parse::<u8>() {
        return Ok(id);
    }
    let (id, stage) = lookup(arg, fx_f)?;
    match fx_f {
        Some(f) if f != stage => Err(ControlError::Usage(format!(
            "knob '{arg}' belongs to effect {stage}, but this run selects effect {f}"
        ))),
        _ => Ok(id),
    }
}

/// The knob id `key` names and the normalised level that carries the real-unit `value` on the
/// wire, on stage `fx_f` as [`resolve_knob`] takes it. A value outside the parameter's range, or an
/// unknown key, is refused with the translation's own message, never clamped.
pub fn real_to_level(key: &str, value: f64, fx_f: Option<u8>) -> Result<(u8, f64), ControlError> {
    fn position<C: ControlSurface>(key: &str, value: f64, id: u8) -> Result<f32, String> {
        C::from_real_values(&[(key, value as f32)]).map(|c| c.positions()[usize::from(id)])
    }
    let (id, stage) = lookup(key, fx_f)?;
    let position = match stage {
        FX_PATCH => position::<Controls>(key, value, id),
        FX_RESONATOR => position::<ResonatorControls>(key, value, id),
        _ => position::<PedalDroneControls>(key, value, id),
    }
    .map_err(ControlError::Usage)?;
    Ok((id, f64::from(position)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(e: ControlError) -> String {
        match e {
            ControlError::Usage(s) => s,
            other => panic!("not a usage error: {other:?}"),
        }
    }

    #[test]
    fn ids_and_names_resolve_to_the_same_knob() {
        assert_eq!(resolve_knob("3", Some(FX_RESONATOR)).unwrap(), 3);
        assert_eq!(resolve_knob("spread", Some(FX_RESONATOR)).unwrap(), 3);
        assert_eq!(resolve_knob("root_hz", None).unwrap(), 0);
        assert_eq!(resolve_knob("gain_db", Some(FX_PATCH)).unwrap(), 1);
    }

    #[test]
    fn a_name_from_the_other_stage_or_no_stage_is_refused_naming_it() {
        let e = usage(resolve_knob("root_hz", Some(FX_PATCH)).unwrap_err());
        assert!(e.contains("root_hz"), "{e}");
        let e = usage(resolve_knob("bogus", None).unwrap_err());
        assert!(e.contains("bogus") && e.contains("damping"), "{e}");
    }

    #[test]
    fn knob_ids_past_the_stage_are_refused() {
        assert!(check_knob_for_stage(FX_PATCH, 1).is_ok());
        let e = usage(check_knob_for_stage(FX_PATCH, 2).unwrap_err());
        assert!(e.contains("knob 2"), "{e}");
        assert!(check_knob_for_stage(FX_RESONATOR, 12).is_ok());
        assert!(check_knob_for_stage(FX_RESONATOR, 13).is_err());
        assert!(check_knob_for_stage(0, 200).is_ok());
    }

    #[test]
    fn the_modulation_and_tracking_keys_resolve_and_map_on_the_resonator() {
        let names = [
            "follower_depth",
            "walk_depth",
            "follower_attack_ms",
            "follower_release_ms",
            "walk_rate_hz",
            "root_source",
            "root_offset_semitones",
            "root_offset_cents",
        ];
        for (i, name) in names.iter().enumerate() {
            assert_eq!(
                resolve_knob(name, Some(FX_RESONATOR)).unwrap(),
                5 + i as u8,
                "{name}"
            );
        }
        assert_eq!(resolve_knob("12", Some(FX_RESONATOR)).unwrap(), 12);
        let (id, level) = real_to_level("follower_depth", 0.5, None).unwrap();
        assert_eq!(id, 5);
        assert!((level - 0.5).abs() < 1e-6, "{level}");
        assert_eq!(real_to_level("root_source", 2.0, None).unwrap().0, 10);
        assert!(resolve_knob("follower_depth", Some(FX_PATCH)).is_err());
    }

    #[test]
    fn real_values_map_through_the_dsp_tables() {
        let (id, level) = real_to_level("damping", 0.5, None).unwrap();
        let want = ResonatorControls::from_values(&[("damping", 0.5)])
            .unwrap()
            .positions[2];
        assert_eq!((id, level), (2, f64::from(want)));
        let (id, level) = real_to_level("gain_db", -6.0, None).unwrap();
        let want = Controls::from_values(&[("gain_db", -6.0)]).unwrap().knobs[1];
        assert_eq!((id, level), (1, f64::from(want)));
    }

    #[test]
    fn out_of_range_and_unknown_real_values_name_the_key() {
        let e = usage(real_to_level("damping", 3.0, None).unwrap_err());
        assert!(e.contains("damping"), "{e}");
        let e = usage(real_to_level("excitation_preset", 1.5, None).unwrap_err());
        assert!(e.contains("excitation_preset"), "{e}");
        let e = usage(real_to_level("nope", 1.0, None).unwrap_err());
        assert!(e.contains("nope"), "{e}");
    }

    #[test]
    fn the_drone_has_ten_knobs_and_the_pedal_is_the_fourth() {
        let names = [
            "level_db",
            "cutoff_hz",
            "resonance",
            "gate",
            "attack_ms",
            "release_ms",
            "detune_cents",
            "saw",
            "decay_ms",
            "sustain",
        ];
        for (i, name) in names.iter().enumerate() {
            assert_eq!(
                resolve_knob(name, Some(FX_PEDAL_DRONE)).unwrap(),
                i as u8,
                "{name}"
            );
        }
        assert!(check_knob_for_stage(FX_PEDAL_DRONE, 9).is_ok());
        assert!(check_knob_for_stage(FX_PEDAL_DRONE, 10).is_err());
        assert_eq!(resolve_knob("gate", None).unwrap(), 3);
        assert_eq!(real_to_level("gate", 1.0, None).unwrap(), (3, 1.0));
        let e = usage(resolve_knob("gain_db", Some(FX_PEDAL_DRONE)).unwrap_err());
        assert!(e.contains("gain_db"), "{e}");
    }

    #[test]
    fn a_key_of_two_stages_is_the_selected_ones_and_otherwise_the_patchs() {
        assert_eq!(resolve_knob("cutoff_hz", Some(FX_PEDAL_DRONE)).unwrap(), 1);
        assert_eq!(resolve_knob("cutoff_hz", Some(FX_PATCH)).unwrap(), 0);
        assert_eq!(resolve_knob("cutoff_hz", None).unwrap(), 0);
        let on = |fx_f| real_to_level("cutoff_hz", 800.0, fx_f).unwrap();
        assert_eq!(on(None), on(Some(FX_PATCH)));
        let (id, level) = on(Some(FX_PEDAL_DRONE));
        let want = PedalDroneControls::from_real_values(&[("cutoff_hz", 800.0)])
            .unwrap()
            .positions[1];
        assert_eq!((id, level), (1, f64::from(want)));
    }
}
