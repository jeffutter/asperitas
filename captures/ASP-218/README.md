# ASP-218: tracked resonator, root applied one block behind

`rig` (`seed3 stim-excerpt`, bootloaded, 10 s window, excerpt slot 2 = octave_mandolin_fast_run) with
`--fx-f 2` and the automation `root_source=2 root_hz=110 follower_depth=0.6 walk_depth=0.5
walk_rate_hz=2`. Passes against the offline render: residual RMS -41.3 dB, peak -42.2 dB.
`compare.rs` uses this capture as its low-pitched resonator reference.
