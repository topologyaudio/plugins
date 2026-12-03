# IronJaw design system (plugins + website)

Brand: **IronJaw** (one word, capital J). Site: https://ironjawaudio.com. Vendor string in hosts: "IronJaw".
One look for every IronJaw plugin UI and for the website: sleek, flat **matte grey** with a clean **orange** accent tone.
No lighting effects: no glows, no gradients, no drop shadows. Orange expresses values (dial arcs, pointers, active choices, meters). Values here are the source of
truth; the Rust UI kit (`crates/ij-ui/src/theme.rs`) and the site CSS (`--ij-*` custom properties) copy them.

## Colour
| Token | Hex | Use |
| --- | --- | --- |
| bg | #1c1d20 | window / page background (matte charcoal) |
| bg-deep | #151618 | recessed wells, segment tracks, meter troughs |
| panel | #26282c | panels |
| raised | #34363b | knob caps, raised buttons |
| raised-hi | #44474d | hover state of raised surfaces |
| edge | #3a3c42 | 1 px panel outlines |
| text | #ece8e2 | primary text (warm white) |
| muted | #8e8b86 | labels, secondary text (warm grey) |
| faint | #5d5b58 | tick marks, disabled |
| orange | #ff7a1a | THE accent: value rings, active states, LEDs, links |
| orange-hi | #ffa45c | hover / drag state of orange elements |
| clip | #ff3b30 | clip / over only |

Rules: flat fills only. Orange is an accent tone on matte grey (arcs, pointers, active text, meter segments, small labels), never a large fill and never a glow. No textures, gradients, shadows, screws or chrome.

## Shape and type
- Radius: 16 px panels, 10 px controls, pills fully round. Spacing grid 8 px; 24 px window edge.
- Type: Inter. Labels 10.5 px uppercase, tracking +8%, muted. Values 13 px Medium, tabular. Plugin name 20 px
  Medium. The IRONJAW wordmark is Inter Medium uppercase, tracking +30%, orange.
- Knobs: flat grey cap, thin dark gap, a recessed grey ring track with grey ticks outside, the value arc and a short pointer in flat orange. Primary controls are large (88 px), secondary 60 px. Drag vertical, Shift fine, double-click reset.
- Selectors (choice params): flat bg-deep track; the active segment is a flat raised grey pill with orange text.
- Header: IRONJAW wordmark + plugin name + device tag, meters right (LED-style segment bars, lit segments orange).
  Footer strip: model description left, version right, both faint.
- Meters: flat troughs; lit segments are flat orange; gain reduction drawn from the right.
- Website: same flat palette; cards are matte panels with a 1 px edge; orange for links, labels and active/hover states only.

## Website (ironjaw-site), from 2026-12-02
- Typeface: Archivo variable (weight + width axes), one file, self-hosted. Headings wide (116%) and heavy,
  text regular. Sentence case everywhere; no all-caps labels above headings, no arrows on links.
- Hero: every plugin as a diagonal slice (skewed columns). Hover or keyboard focus widens and lifts a slice
  and dims the rest; click opens the plugin. CSS only. On phones the slices become a 2-column grid of crops.
- Test sheets: measurements are shown on a light, paper-toned sheet (#e8e5de, ink #1c1d20, orange #e55a00),
  like the printed test report that ships with studio hardware. Reference in ink, IronJaw in orange on top.
  This is the one loud element; everything else stays flat matte grey.
- Structure is ruled lines and tables, not cards. Brand is general (free open-source plugins); "Analog
  Classics" is one collection, so circuit/hardware wording stays inside that collection.
