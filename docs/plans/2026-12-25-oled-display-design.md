# OLED display design

Status: accepted by the owner, 2026-12-25. No code exists yet, and nothing here has run on a panel.

## Goal

Add a 2.42 inch SSD1309 128x64 monochrome OLED to the Pod. Version 1 shows what the existing controls
do and changes no gesture. The UI state is built so that a menu to edit the parameters with no control
(spread, walk depth and rate, follower depth, attack and release) can follow once the owner has played
it.

It succeeds when the owner can read every current setting without decoding LED colours, the controls
feel unchanged, and the worst audio block stays within the 600 us budget of decision-001.

Not in version 1: the edit menu, screen dimming, waveform or spectrum views, DMA transfers.

## Wiring

All pins are on the Pod's `P2` header (Electrosmith Pod databrief, page 3). No binary uses them.

| Panel | Pod header | Seed pin |
|---|---|---|
| SCL (clock) | SCK | D8 / PG11 |
| SDA (data) | MO | D10 / PB5 |
| CS | SS | D7 / PG10 |
| DC | MI (the panel sends nothing back) | D9 / PB4 |
| RES | SCL | D11 / PB8 |
| VCC | 3V3 Digital | - |
| GND | GND | - |

Open until the panel is on the bench:

- That the module is set to SPI. Seven pins including DC and CS mean SPI. No HiLetgo datasheet was
  found; a similar Waveshare module selects the bus with resistors and ships as SPI.
- Its supply current, and whether the Seed3's 3.3 V rail carries it.

## Libraries

| Crate | Use |
|---|---|
| `embedded-graphics` 0.8 | All drawing, with its built-in monospace fonts |
| `ssd1306` 0.10 | Panel driver, on `embedded-hal` 1.0, in buffered graphics mode |
| `embedded-graphics-simulator` 0.8, default features off (no SDL) | PNG output, host only |

`ssd1306` does not name the SSD1309. Its startup commands closely match the SSD1309 variant in
`oled_async`, so it probably works; first light is the proof. If it fails, use that variant's
sequence.

Rejected:

- `ssd1309`: last released in 2023, on `embedded-hal` 0.2.
- `oled_async` with DMA: DMA1 and DMA2 cannot read DTCM, where the bootloaded image keeps its stack and
  statics (`firmware/memory-bootloaded.x`). Every command and frame would need a copy in D2 SRAM.
- `buoyant` and `embedded-menu`: few users, and a 128x64 screen needs hand-placed pixels anyway.

## Structure

- `crates/asperitas-ui` (new, `no_std`, no hardware types): `UiSnapshot`, `Ui`, `View`, widgets, `draw`.
- `firmware/src/display.rs` (new): SPI1, the control pins, reset, flush, and the display task.
- A cargo feature `display`, additive and not in `default`, so a build with the display can be measured
  against the same build without it.

### Tasks

| Work | Runs in |
|---|---|
| Audio callback | SAI1 interrupt executor, P6, unchanged |
| Flash and MDMA interrupts | P7, unchanged |
| Control task (1 kHz) | Its own interrupt executor, P8 |
| Display task (at most 20 frames a second), USB console | Thread mode |

The control task moves because the encoder needs 1 kHz polling and drawing would otherwise delay it. A
full frame is 1024 bytes: about 1.4 ms on the bus at 6 MHz, longer once audio preempts it. The 6 MHz
assumes SPI1's clock is 48 MHz, which the driver ticket must confirm. SPI is blocking.

## State

Data flows one way.

1. `ResonatorSurface` still owns every control. The UI holds no second copy of a value.
2. The control task publishes a `UiSnapshot` every 50 ms through an `embassy_sync` `Signal`; the latest
   one wins. The snapshot is `Copy` and holds:
   - the 13 real values with host overrides merged in
   - fine-tune, effective root, input peak and follower level
   - preset slot, gesture and last result
   - the physical position of each knob and whether a recalled value is still held
3. `Ui` takes a snapshot and the time and returns a `View`: what is shown, rounded to pixels and digits.
   A `View` equal to the last one is neither drawn nor sent.

`Ui` owns only what is temporary: which overlay is up and when it ends. The edit menu becomes a second
screen in `Ui`, with its input routed in the surface as the preset gesture is.

## Screens

Home:

- Root: large note name and cents, then `TRACKED` with its offset or `MANUAL`, and a `FINE` badge. While
  tracked, the note is the effective root.
- Structure and damping bars. After a recall, a tick marks where the knob sits until it takes over.
- Bottom row: excitation preset, slot, input meter, follower meter.

Overlays:

- Value changed: name, value and a large bar for 1 s. A knob must move about 1 % first, so ADC noise does
  not open it.
- Button 2 held: `SLOT n`, `click: recall`, `hold: save`.
- Result: `RECALLED`, `SAVED` or `FAILED`.

The widgets are plain functions (`bar`, `meter`, `badge`, `note`) over any
`DrawTarget<Color = BinaryColor>`. The LEDs keep their meaning.

## Failures

- A missing panel cannot be detected, because it never answers. The firmware runs the same without one.
- An SPI error is logged once; after 1 s the panel is reset and started again. Audio and controls never
  wait on the display.
- The panel starts after audio, so its reset delay cannot stall the audio ring.

## Testing

Without the panel:

- Host tests of `Ui`: overlay timing, the knob threshold, recall ticks, and no redraw without a change.
- PNG goldens of every screen and overlay, and a contact sheet for the owner to review.
- On the board: `rig` with a load that redraws and flushes every frame, against the same build without
  it. The worst block must be 600 us or less. The last measured worst case without a display is 500 us;
  drawing may raise it by evicting the callback's cache lines.

With the panel:

- The owner checks orientation, legibility and the feel of the controls.
- A loopback capture compares the noise floor with the panel on and off. Its voltage converter and
  periodic updates may be audible.
