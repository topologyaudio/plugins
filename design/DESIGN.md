# Topology Audio design system (plugins and launcher)

Brand: **Topology Audio**. Site: https://topologyaudio.com. Vendor string in hosts: "Topology Audio".
Theme: **Graphite**. Window layout: **Bench**. Crate, id and folder names keep `ij` / `IronJaw`: only what a
user reads was renamed (see "Rules that do not bend").

The values in `crates/ij-ui/src/theme.rs` are the source of truth for code; they come from the brand kit's
`tokens.json`. The launcher copies them into `crates/ij-launcher/src/theme.rs` (it does not link the kit).

## Graphite tokens

| Token | Hex | Use |
| --- | --- | --- |
| canvas | #141719 | window background |
| carbon | #101214 | display wells, value fields, selector tracks, meter troughs |
| panel | #1D2124 | panels and pop-up panels |
| raised | #202529 | dial caps, raised controls (hover #2A3035) |
| border | #343B40 | every 1 px edge and rule |
| text | #E8EDEF | primary text, pointers, markers |
| muted | #89969F | labels, axis numbers, major ticks |
| faint | #66727B | minor ticks, dashed reference lines (not for text) |
| signal | #85C8B3 | the brand accent: connected and active states, and products without their own accent |
| analysis | #78A9DE | measured secondary curves, crosshairs |
| warning | #D7B36A | peak hold, cautions |
| critical | #DE7777 | clipping only |
| automation | #B49BD9 | links, humanize, automation |

One muted accent per product: FET-76 #A6B7C7, Opto-2A #D8C69C, P-EQ 1A #8FB6AE, Tape 800 #CD9C70, G-Bus #97A9BD,
2500 #B49B9A; everything else uses signal. Radii: 4 px panels, 2 px controls. Flat fills only.

Type: Space Grotesk Bold for product names, Inter for labels and text, IBM Plex Mono for every number, value
and axis. All three are bundled in `crates/ij-ui/assets` under the SIL Open Font Licence.

## Bench: the window layout

The measurement leads. Each window shows what the processor is doing with real data from the model, on labelled
axes, above one ruled strip of numbered controls. Nothing is decorative: if a curve or a number cannot come from
the model, it is not drawn.

## Window anatomy (top to bottom)

| Zone | Size | Contents |
| --- | --- | --- |
| Header | 52 px, 1 px rule below | Mark 24 px, product name, tag chip. Right side: preset selector, A/B, Link status, each only once it works |
| Display | 12 px below header, 20 px side margins | One carbon well split into panes by 1 px rules |
| Control strip | 16 px below display, 20 px side margins | Controls in signal order, groups split by 1 px vertical rules. No boxed panels |
| Status line | 28 px, 1 px rule above | Model description left. Right, in mono: sample rate, oversampling if the model has it, version |

Window width is 960 px for the classics. Height follows the content (FET-76 540 px). Wider or two-row strips are
allowed when a plugin has more controls; the zones and their order never change.

## Display

- Well: fill `carbon` #101214, 1 px `border` #343B40, radius 4. Pane padding 12 px top and bottom, 14 px sides.
- Each pane has a caps label top left (with its unit) and may have one large readout top right.
- Plot frame 1 px `border`. Grid lines #23292D (minor #1C2125, decade or major #262C31). Zero or unity reference
  lines dashed `faint` #66727B.
- Every axis is labelled with numbers in mono 9 px `muted`. Frequency axes are logarithmic, 20 Hz to 20 kHz.
  Level axes are in dB.
- Data trace: 2 px in the product accent, with a flat 12 to 13 % fill of the same colour toward the reference line.
- Secondary or component curves: 1.2 px dashed `analysis` #78A9DE.
- Operating point or cursor: 4 px ring, `canvas` fill, 1.5 px `text` stroke, with a 1 px dashed `analysis`
  crosshair to the axes.
- Peak hold: 1 px dashed `warning` #D7B36A.
- Large readout: mono 24 px medium, unit in 12 px `muted`.
- Minus signs are the real minus character (U+2212) everywhere.

### Level meters

Vertical, 12 px wide, segmented (2.5 px lit, 1.5 px gap), unlit #262B2F, lit in the product accent, top segment
`critical` at clip. Scale 0 to −60 dBFS labelled every 12 dB between the bars, IN and OUT captions and the numeric
value under each bar. Classics show input and output.

## Control strip

- Dials: 116 to 120 px including scale, 270 degree sweep. Minor ticks `faint`, major ticks `muted`, a numeral at
  every major (or every second major when crowded) in mono 10 px `muted`. Track `carbon`, value arc 2.5 px in the
  product accent, flat cap `raised` with 1 px `border`, pointer 2 px `text`. Value field below in mono 12 px.
  Bipolar dials start the arc at the centre and label the scale with signed numbers.
- Stepped choices: segmented selector, `carbon` track with 1 px `border`, active segment #2A3035 with a 2 px accent
  underline.
- Labels: Inter medium 10 px, caps, tracking 0.1 em, `muted`, above each control.
- Groups follow the signal order and are separated by 1 px vertical rules with 12 to 24 px padding.

## Type

Space Grotesk 600 for the product name. Inter for labels. IBM Plex Mono for every number, value and axis.
All three are OFL: bundle the font files in `ij-ui/assets` (until then the fallbacks stand).

## What each plugin shows

| Plugin | Display panes | Strip groups (in order) |
| --- | --- | --- |
| FET-76 | Transfer curve with operating point, gain-reduction history (5 s), levels | Input, Output / Attack, Release / Ratio, Mix |
| Opto-2A | Transfer curve for the current mode, gain-reduction history, levels | Gain, Peak Reduction / Mode, Emphasis / Mix |
| G-Bus | Transfer curve, gain-reduction history, levels | Threshold, Make Up / Ratio, Attack, Release / SC HPF, Mix |
| 2500 | Transfer curve (knee and type visible), gain-reduction history, levels | Threshold, Gain, Vari Release / Ratio, Attack, Release / Knee, Thrust, Type / Mix |
| P-EQ 1A | Frequency response with the LF and HF components, levels | Low frequency / High frequency / High cut / Output |
| Tape 800 | Frequency response (speed, emphasis, head bump), harmonic spectrum of a probe tone, levels | Input, Output / Speed, Emphasis EQ / Tape, Cal level |
| Spacemaker | The existing cut-by-band view, moved into the well with labelled axes, plus levels | Existing groups in ruled strips (two rows) |

Launcher, Cohort 2 and Pulsar keep their own layouts. They take the tokens, type, dials, selectors, plots and
meters from the same kit, each in its own pass.

## Where the style lives (so plugins cannot drift)

All drawing is in the shared kit `ironjaw-oss/crates/ij-ui`. A plugin never paints its own widgets or picks its
own colours: it names its panes and controls, and the kit draws them.

Kit work, done once:

1. Theme: bundle the three fonts, add the grid colours.
2. `plot` module: axes (dB, log Hz, time), frame, grid, trace with fill, component curve, marker with crosshair,
   peak line, readout.
3. `Knob`: numbered scale, numerals from the parameter's own value formatting at the major positions.
4. Vertical level meters; add `in_db` to `Meters` next to `out_db` and `gr_db`.
5. Shell: `create_editor` and `ij_device_plugin!` take a `display` and a `strip` in place of one `body`, and draw
   header, well, strip and status line themselves.
6. Gain-reduction history: a ring buffer in the GUI state filled from `gr_db` each frame (no audio-thread change).
7. Models expose their curves for drawing (`static_curve`, `response`), evaluated on a UI-side copy with the
   current parameters, never on the audio thread.

## Rules that do not bend

- Flat only: no glows, gradients, shadows or textures.
- Real data only. Label anything simulated.
- Every existing parameter keeps its id, range, default and behaviour. Compare the parameter list before and after.
- No control is drawn before it works (preset selector, A/B, Link).
- Never rename VST3 or CLAP ids, parameter ids, crate names or data folders (see `implementation/REBRAND-AUDIT.md`).

## Acceptance for each plugin

1. Parameter list identical to before (ids, ranges, defaults).
2. Screenshot from `tools/shot.ps1` at 1x and 2x matches the golden reference on: zone sizes, margins, type sizes,
   dial geometry, colours, axis labelling.
3. Curves change when the controls move, and match a measurement of the plugin's output.
4. Meters read the same as a host meter on the same signal.
5. Tested in at least one host (REAPER testbed): automation, preset recall, resize or DPI scale.

## Links and humanize (every dial)

Right-click any continuous dial:

- **Link to Topology instance**: lists every Topology plugin publishing audio (each instance offers its input and
  its output). The dial then follows that audio's level. The host parameter does not move; the model sees the
  dial's position plus the link's offset.
- **Humanize**: slow random variation. Amount, rate and smoothness are set in the menu.
- **Manage links** (once a link exists): depth, sensitivity, floor and ceiling, attack and release, the band the
  link listens to, curve and direction, with the source's status and live level.
- **Clear links**.

On the dial a linked or humanized control shows a thin `automation` violet arc for the range it can move over,
a dot for where it is held now, and a small depth bar in the open bottom of the scale (drag to set how far the
first route reaches, double-click to reset). Stepped selectors cannot be linked.

Code: `ij-ui/src/mods.rs` (engine, on the ij-tap audio taps) and `ij-ui/src/modui.rs` (menu, marks, panel).
Routes are saved with the project.

## Build status (2026-12-03, branch `topology/bench`, worktree `.wt\topology-bench`)

Built in the kit and in all seven plugins of the ironjaw-oss repo: FET-76, Opto-2A, G-Bus, 2500, P-EQ 1A,
Tape 800 and Spacemaker (commits 9fb5d9a, 5e0f1e4); screenshots in `design/shots/bench/`. Curves are measured
from a copy of each model (`bench::probe`); Spacemaker keeps its own cut-by-band display inside the well
(`create_editor_custom`). Not done: launcher, Pulsar, Cohort 2 (all three draw their own controls and need their
own pass), the two brand fonts (not bundled yet), any test inside a DAW. Windows: 960 x 540, except 2500
(1060 wide), P-EQ 1A (556 high) and Spacemaker (1084 x 660, two strip rows).
