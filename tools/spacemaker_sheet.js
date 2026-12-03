// node tools/spacemaker_sheet.js [lab.json] [out.html] - the Topology Spacemaker test sheet as one self-contained page (static
// SVG charts, no script), from the measurements of tools/spacemaker_lab.js. Same treatment as the website's test
// sheets (design/DESIGN.md): a paper-toned sheet, ruled lines and tables. Spacemaker is an original design, so the sheet
// measures it against its own specification: the specification in ink, the measurement on top in orange.
const fs = require('fs'), path = require('path');
const root = path.join(__dirname, '..');
const src = process.argv[2] || path.join(root, 'design', 'lab', 'spacemaker.json');
const out = process.argv[3] || path.join(root, 'design', 'lab', 'spacemaker-test-sheet.html');
const d = JSON.parse(fs.readFileSync(src, 'utf8'));
const version = (fs.readFileSync(path.join(root, 'Cargo.toml'), 'utf8').match(/^version = "([^"]+)"/m) || [])[1] || '';

const W = 560, H = 250, M = { l: 46, r: 14, t: 12, b: 36 };
const f1 = (x) => (Math.round(x * 10) / 10).toString();
const esc = (s) => String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;');
const hz = (v) => (v >= 1000 ? `${v / 1000}k` : `${v}`);
const sgn = (v) => `${v}`.replace('-', '−');
const dB = (v, digits = 1) => (v <= -200 ? 'below −200' : sgn(v.toFixed(digits)));
const ticks = (min, max, step) => { const t = []; for (let v = min; v <= max + 1e-9; v += step) t.push(Math.round(v * 100) / 100); return t; };

// series: { x, y, cls: 'ln-ref' | 'ln-ij' | 'ln-ij ln-2' ..., tag }
function chart(s) {
  const pw = W - M.l - M.r, ph = H - M.t - M.b, { x, y } = s;
  const sx = (v) => M.l + (x.log ? Math.log(v / x.min) / Math.log(x.max / x.min) : (v - x.min) / (x.max - x.min)) * pw;
  const sy = (v) => M.t + (1 - (Math.min(y.max, Math.max(y.min, v)) - y.min) / (y.max - y.min)) * ph;
  const line = (xs, ys) => xs.map((xv, i) => [xv, ys[i]]).filter(([xv]) => xv >= x.min && xv <= x.max).map(([xv, yv], i) => `${i ? 'L' : 'M'}${f1(sx(xv))} ${f1(sy(yv))}`).join('');
  const grid =
    y.ticks.map((v) => `<line class="ch-grid" x1="${M.l}" x2="${W - M.r}" y1="${f1(sy(v))}" y2="${f1(sy(v))}"/><text class="ch-tick" x="${M.l - 7}" y="${f1(sy(v) + 3.5)}" text-anchor="end">${sgn(y.fmt ? y.fmt(v) : v)}</text>`).join('') +
    x.ticks.map((v) => `<line class="ch-grid" x1="${f1(sx(v))}" x2="${f1(sx(v))}" y1="${M.t}" y2="${H - M.b}"/><text class="ch-tick" x="${f1(sx(v))}" y="${H - M.b + 15}" text-anchor="middle">${sgn(x.fmt ? x.fmt(v) : v)}</text>`).join('');
  const paths = s.series.map((p) => `<path class="${p.cls}" d="${line(p.x, p.y)}"/>`).join('');
  const tags = s.series.filter((p) => p.tag).map((p) => `<text class="ch-tag${p.tag.cls ? ' ' + p.tag.cls : ''}" x="${f1(sx(p.tag.x) + (p.tag.dx || 0))}" y="${f1(sy(p.tag.y) + (p.tag.dy || 0))}" text-anchor="${p.tag.anchor || 'start'}">${esc(p.tag.text)}</text>`).join('');
  return `<svg class="chart" viewBox="0 0 ${W} ${H}" role="img" aria-label="${esc(s.label)}">
${grid}${s.under ? s.under(sx, sy) : ''}
<text class="ch-axis" x="${M.l + pw / 2}" y="${H - 3}" text-anchor="middle">${esc(s.xLabel)}</text>
<text class="ch-axis" transform="translate(11 ${M.t + ph / 2}) rotate(-90)" text-anchor="middle">${esc(s.yLabel)}</text>
${paths}${tags}
</svg>`;
}
const figure = (title, stat, svg, note) => `<figure class="sheet-chart">
  <figcaption><span class="sheet-chart-title">${esc(title)}</span><span class="sheet-chart-stat">${esc(stat)}</span></figcaption>
  ${svg}
  <p class="sheet-note">${note}</p>
</figure>`;
const shade = (sx, a, b) => `<rect class="ch-burst" x="${f1(sx(a))}" y="${M.t}" width="${f1(sx(b) - sx(a))}" height="${H - M.t - M.b}"/>`;
const fAxis = (min, max, t) => ({ min, max, log: true, ticks: t, fmt: hz });
const neg = (v) => v.map((x) => -x);
// several measured curves: orange, getting lighter
const tone = (i, n) => (i === n - 1 ? 'ln-ij' : `ln-ij ln-${Math.min(3, n - 1 - i)}`);

// ---------- charts ----------
const st = d.static;
const staticMax = Math.max(...st.map((s) => s.max)), staticMean = Math.max(...st.map((s) => s.err));
const staticC = figure('Cut against key level', `mean error ${staticMean.toFixed(1)} dB, largest ${staticMax.toFixed(1)} dB`, chart({
  label: `Cut against key level for ratios ${st.map((s) => s.ratio).join(', ')} to 1, threshold minus 30 dB, measured against the gain-computer formula.`,
  x: { min: -60, max: 0, ticks: ticks(-60, 0, 12) }, y: { min: 0, max: 24, ticks: ticks(0, 24, 6) },
  series: st.flatMap((s, i) => { const xi = [28, 26, 21][i]; return [{ x: s.x, y: s.want, cls: 'ln-ref' }, { x: s.x, y: s.meas, cls: 'ln-ij', tag: { x: s.x[xi], y: s.want[xi], dx: -6, dy: -4, anchor: 'end', text: `${s.ratio} : 1` } }]; }),
  xLabel: 'Key level at the band (dBFS)', yLabel: 'Cut (dB)', under: (sx) => shade(sx, -33, -27),
}), `Threshold −30 dB (the shaded strip is the 6 dB soft knee), Depth 24 dB, Spread off, one tone in the key. Deep cuts read a little shallow: ${st[1].meas.at(-1).toFixed(1)} dB instead of ${st[1].want.at(-1).toFixed(1)} dB at ${st[1].ratio} : 1 with the key at 0 dBFS.`);

const depthC = figure('Depth dial against measured cut', `within ${d.depth.max.toFixed(2)} dB`, chart({
  label: `Measured cut against the Depth setting with a loud tone key. Largest difference ${d.depth.max} dB.`,
  x: { min: 0, max: 24, ticks: ticks(0, 24, 6) }, y: { min: 0, max: 24, ticks: ticks(0, 24, 6) },
  series: [{ x: d.depth.x, y: d.depth.x, cls: 'ln-ref' }, { x: d.depth.x, y: d.depth.meas, cls: 'ln-ij' }],
  xLabel: 'Depth (dB)', yLabel: 'Measured cut (dB)',
}), `A tone 54 dB over the threshold in the key, so every band near it cuts to Depth. The bands overlap, and each band's gain is set so the overlap adds up to the dial and no more.`);

const flatC = figure('Every band cutting at once', `ripple ${d.flat.map((f) => f.ripple.toFixed(1)).join(' / ')} dB`, chart({
  label: `Average gain against frequency with pink noise in the key and every band at Depth 6 and 12 dB.`,
  x: fAxis(20, 20000, [20, 100, 1000, 10000, 20000]), y: { min: -15, max: 3, ticks: ticks(-15, 3, 3) },
  series: d.flat.flatMap((f) => [{ x: [20, 20000], y: [-f.depth, -f.depth], cls: 'ln-ref ln-thin' }, { x: f.f, y: f.v, cls: 'ln-ij', tag: { x: 25, y: -f.depth, dx: 0, dy: -6, text: `Depth ${f.depth} dB` } }]),
  xLabel: 'Frequency (Hz)', yLabel: 'Gain (dB)',
}), `Pink noise in the key, every band far over the threshold. Between band centres the cut is up to ${d.flat[1].ripple.toFixed(1)} dB shallower than the dial at Depth 12 dB. Outside 40 Hz to 18 kHz (the default range) the cut tapers off.`);

const att = d.timing.filter((t) => t.kind === 'attack'), rel = d.timing.filter((t) => t.kind === 'release');
const timingC = (list, kind, xmin, xmax, xt) => chart({
  label: `Cut against time for ${kind} settings ${list.map((t) => t.dial).join(', ')} ms.`,
  x: { min: xmin, max: xmax, ticks: xt }, y: { min: 0, max: 13, ticks: ticks(0, 12, 3) },
  series: list.map((t, i) => ({ x: t.t, y: t.v, cls: tone(i, list.length), tag: { x: kind === 'attack' ? t.meas : 500 + t.meas, y: 12 * (kind === 'attack' ? 1 - Math.exp(-1) : Math.exp(-1)), dx: 5, dy: kind === 'attack' ? 12 + i * 0 : -6, text: `${t.dial} ms` } })),
  xLabel: kind === 'attack' ? 'Time from the start of the key (ms)' : 'Time from the start of the key (ms); key stops at 500', yLabel: 'Cut (dB)',
  under: (sx, sy) => `<line class="ch-target" x1="${M.l}" x2="${W - M.r}" y1="${f1(sy(12 * (kind === 'attack' ? 1 - Math.exp(-1) : Math.exp(-1))))}" y2="${f1(sy(12 * (kind === 'attack' ? 1 - Math.exp(-1) : Math.exp(-1))))}"/>` + (kind === 'release' ? shade(sx, xmin, 500) : shade(sx, 0, xmax)),
});
const attC = figure('Attack', att.map((t) => `${t.dial} → ${t.meas} ms`).join(', '), timingC(att, 'attack', -10, 120, [0, 25, 50, 75, 100]),
  `Depth 12 dB, a ${d.bandHz} Hz tone in the key from 0 ms (shaded). Attack is a time constant: the cut reaches 63 % (the dashed line) one attack time after the key arrives. The detector adds about 2 ms.`);
const relC = figure('Release', rel.map((t) => `${t.dial} → ${t.meas} ms`).join(', '), timingC(rel, 'release', 400, 2000, [500, 1000, 1500, 2000]),
  `The cut falls to 37 % (the dashed line) one release time after the key stops. At short settings a loud key adds time: here it sits 34 dB over the threshold and takes about 10 ms to fall back to where the cut eases.`);

const lookC = figure('Lookahead', d.lookahead.map((l) => `${l.look} ms: ${sgn(l.onset)} ms`).join(', '), chart({
  label: `Cut against time around the start of the key for lookahead 0, 5 and 10 ms.`,
  x: { min: -15, max: 20, ticks: [-15, -10, -5, 0, 5, 10, 15, 20] }, y: { min: 0, max: 13, ticks: ticks(0, 12, 3) },
  series: d.lookahead.map((l, i) => ({ x: l.t, y: l.v, cls: tone(d.lookahead.length - 1 - i, d.lookahead.length), tag: { x: l.onset, y: 1, dx: -4, dy: 0, anchor: 'end', text: `${l.look} ms` } })),
  xLabel: 'Time from the start of the key (ms)', yLabel: 'Cut (dB)', under: (sx) => shade(sx, 0, 20),
}), `Attack 2 ms. The main signal is delayed by the lookahead and reported to the host as latency (${d.lookahead.map((l) => l.lat).join(', ')} samples at 44.1 kHz), so the cut is in place when the key arrives. The labels mark where the cut passes 1 dB.`);

const bandsC = figure('Band count', `8 to 48 bands`, chart({
  label: `Gain around a 1 kilohertz tone key for 8, 16, 24, 32 and 48 bands.`,
  x: fAxis(100, 10000, [100, 200, 500, 1000, 2000, 5000, 10000]), y: { min: -15, max: 3, ticks: ticks(-15, 3, 3) },
  series: d.bands.map((b, i) => ({ x: b.f, y: b.v, cls: tone(d.bands.length - 1 - i, d.bands.length) })),
  xLabel: 'Frequency (Hz)', yLabel: 'Gain (dB)',
  under: (sx, sy) => `<text class="ch-tag" x="${f1(sx(1000))}" y="${f1(sy(-13.4))}" text-anchor="middle">widest: 8 bands, narrowest: 48</text>`,
}), `Depth 12 dB, a 1 kHz tone 14 dB over the threshold, Spread off. More bands make a narrower cut: use fewer for broad masking, more for a single voice or instrument.`);

const tiltC = figure('Tilt', `−3, 0 and +3 dB/oct`, chart({
  label: `Average gain against frequency with pink noise in the key, for tilt minus 3, 0 and plus 3 dB per octave.`,
  x: fAxis(20, 20000, [20, 100, 1000, 10000, 20000]), y: { min: -24, max: 3, ticks: ticks(-24, 3, 6) },
  series: d.tilt.map((t, i) => ({ x: t.f, y: t.v, cls: t.tilt === 0 ? 'ln-ref ln-thin' : 'ln-ij', tag: t.tilt === 0 ? null : { x: t.tilt < 0 ? 60 : 9000, y: t.tilt < 0 ? -17 : -17, dx: 0, dy: -8, anchor: t.tilt < 0 ? 'start' : 'end', text: `${t.tilt > 0 ? '+' : '−'}3 dB/oct` } })),
  xLabel: 'Frequency (Hz)', yLabel: 'Gain (dB)',
}), `Depth 9 dB, pink noise in the key. Tilt changes Depth by so many dB per octave away from 1 kHz, between 0 and 24 dB: duck the low end harder for a kick, the top harder for a voice.`);

const spreadC = figure('Spread', d.spread.map((s) => s.spread + ' %').join(', '), chart({
  label: `Gain around a 1 kilohertz tone key for spread 0, 50 and 100 percent.`,
  x: fAxis(100, 10000, [100, 200, 500, 1000, 2000, 5000, 10000]), y: { min: -15, max: 3, ticks: ticks(-15, 3, 3) },
  series: d.spread.map((s, i) => ({ x: s.f, y: s.v, cls: tone(d.spread.length - 1 - i, d.spread.length), tag: s.spread === 100 ? { x: 2600, y: s.v[s.f.findIndex((f) => f >= 2600)], dx: 6, dy: -4, text: 'Spread 100 %' } : s.spread === 0 ? { x: 1180, y: -6, dx: 6, dy: 0, text: '0 and 50 %' } : null })),
  xLabel: 'Frequency (Hz)', yLabel: 'Gain (dB)',
}), `48 bands, Depth 12 dB. Spread lets each band's cut reach its neighbours, falling off band by band. It keeps a moving voice from opening and closing gaps as its partials shift.`);

const selfC = figure('Self key on a resonance', `${d.self.toneCut.toFixed(1)} dB on the tone, ${d.self.low.toFixed(2)} dB below 1 kHz`, chart({
  label: `Gain against frequency with the key set to Self, on pink noise with a loud 2.5 kilohertz tone.`,
  x: fAxis(100, 10000, [100, 200, 500, 1000, 2000, 5000, 10000]), y: { min: -12, max: 3, ticks: ticks(-12, 3, 3) },
  series: [{ x: d.self.f, y: d.self.v, cls: 'ln-ij' }],
  xLabel: 'Frequency (Hz)', yLabel: 'Gain (dB)',
}), `Key Source Self, Depth 9 dB, threshold −30 dB, 8 : 1, 48 bands. A ${d.self.tone / 1000} kHz tone 10 dB over a noise bed is pulled down; the bed is left alone. Without a sidechain, Spacemaker works as a dynamic resonance tamer.`);

// ---------- tables ----------
const num = (v, digits = 1) => `<td class="num">${dB(v, digits)}</td>`;
const table = (head, rows) => `<div class="table-scroll"><table class="data-table"><thead><tr>${head.map((h, i) => `<th${i ? ' class="num"' : ''} scope="col">${h}</th>`).join('')}</tr></thead><tbody>${rows.join('')}</tbody></table></div>`;
const transT = table(['Setting, silent key', 'Output against input', 'Latency'], d.transparency.map((t) => `<tr><th scope="row">${esc(t.label)}</th>${num(t.null)}<td class="num">${t.lat} samples</td></tr>`).concat(
  [`<tr><th scope="row">Output and Delta added together</th>${num(d.delta.null)}<td class="num"></td></tr>`]));
const stereoT = table(['Apply To', 'Left', 'Right', 'Mid', 'Side'], d.stereo.map((s) => `<tr><th scope="row">${s.apply}</th>${num(-s.left, 2)}${num(-s.right, 2)}${num(-s.mid, 2)}${num(-s.side, 2)}</tr>`));
const cpuT = table(['Bands', 'Seconds for 59 s of audio', 'Faster than real time'], d.cpu.map((c) => `<tr><th scope="row">${c.bands}</th><td class="num">${c.seconds.toFixed(2)}</td><td class="num">${c.realtime}×</td></tr>`));
const progT = table(['Mix with a lead vocal in the key', 'Level drop of the mix', 'Latency'], d.program.map((p) => `<tr><th scope="row">${esc(p.label)}</th>${num(-p.cut, 2)}<td class="num">${p.lat} samples</td></tr>`));

// ---------- page ----------
const staticMeanAll = (st.reduce((a, s) => a + s.err, 0) / st.length).toFixed(1);
const cases = d.transparency.length + st.length * st[0].x.length + d.depth.x.length + d.flat.length + d.timing.length + d.lookahead.length + d.bands.length + d.tilt.length + d.spread.length + d.stereo.length + 2 + 3 + d.program.length + d.cpu.length;
const html = `<title>Spacemaker Test Sheet</title>
<meta name="claude:viewport-fit-sides" content="cover">
<link rel="stylesheet" href="https://fonts.googleapis.com/css2?family=Archivo:wdth,wght@62..125,100..900&display=swap">
<style>
/* IronJaw test sheet (design/DESIGN.md): one paper-toned sheet on the matte charcoal page, ruled lines and tables
   instead of cards. Specification in ink, measurement in orange. One look by design. */
:root {
  color-scheme: dark;
  --bg: #1c1d20; --text: #ece8e2; --muted: #a39f98;
  --paper: #e8e5de; --rule: #c8c4ba; --ink: #1c1d20; --ink-muted: #55524c; --ink-orange: #e55a00; --orange: #ff7a1a;
  --font: 'Archivo', system-ui, -apple-system, 'Segoe UI', Roboto, sans-serif;
}
* { box-sizing: border-box; }
body { background: var(--bg); color: var(--text); font: 400 16px/1.5 var(--font); padding-block: clamp(20px, 4vw, 48px); padding-left: max(16px, env(safe-area-inset-left, 0px)); padding-right: max(16px, env(safe-area-inset-right, 0px)); }
.wrap { max-width: 1180px; margin: 0 auto; display: grid; gap: 20px; }
.brand { display: flex; flex-wrap: wrap; justify-content: space-between; align-items: baseline; gap: 4px 24px; color: var(--muted); font-size: 0.875rem; }
.wordmark { color: var(--orange); font-weight: 560; letter-spacing: 0.3em; font-size: 0.75rem; }
h1, h2, h3, p, dl, dd, figure { margin: 0; }
.sheet { background: var(--paper); color: var(--ink); border-radius: 6px; padding: clamp(18px, 3vw, 36px); display: grid; gap: 22px; min-width: 0; }
.sheet-head { display: flex; flex-wrap: wrap; justify-content: space-between; align-items: flex-end; gap: 16px 40px; padding-bottom: 16px; border-bottom: 2px solid var(--ink); }
.sheet-kind { font-size: 0.875rem; color: var(--ink-muted); }
.sheet-name { font-stretch: 116%; font-weight: 700; font-size: clamp(1.4rem, 2.4vw, 1.9rem); letter-spacing: -0.02em; line-height: 1.1; margin-top: 2px; text-wrap: balance; }
.sheet-fields { display: flex; flex-wrap: wrap; gap: 10px 0; font-variant-numeric: tabular-nums; }
.sheet-fields > div { padding: 0 18px; border-left: 1px solid var(--rule); }
.sheet-fields > div:first-child { padding-left: 0; border-left: 0; }
.sheet-fields dt { font-size: 0.8125rem; color: var(--ink-muted); }
.sheet-fields dd { font-weight: 660; font-size: 1.1875rem; line-height: 1.2; }
.sheet-bar { display: flex; flex-wrap: wrap; justify-content: space-between; gap: 8px 24px; color: var(--ink-muted); }
.sheet-bar p { max-width: 72ch; }
.sheet-legend { display: flex; align-items: center; gap: 8px; color: var(--ink); white-space: nowrap; }
.key { display: inline-block; width: 22px; height: 0; border-top: 3px solid var(--ink); margin-left: 10px; }
.key:first-child { margin-left: 0; }
.key-ij { border-top-color: var(--ink-orange); }
.findings { display: grid; grid-template-columns: repeat(3, 1fr); border-top: 1px solid var(--rule); border-bottom: 1px solid var(--rule); }
.findings > div { padding: 14px 18px 16px; border-left: 1px solid var(--rule); min-width: 0; }
.findings > div:first-child { padding-left: 0; border-left: 0; }
.findings h3 { font-size: 1rem; font-weight: 660; font-stretch: 106%; margin-bottom: 4px; text-wrap: balance; }
.findings p { color: var(--ink-muted); font-size: 0.9375rem; }
.sheet-charts { display: grid; grid-template-columns: 1fr 1fr; border-top: 1px solid var(--rule); border-left: 1px solid var(--rule); }
.sheet-chart { border-right: 1px solid var(--rule); border-bottom: 1px solid var(--rule); padding: 14px 16px 12px; min-width: 0; }
.sheet-chart figcaption { display: flex; flex-wrap: wrap; justify-content: space-between; align-items: baseline; gap: 2px 16px; margin-bottom: 6px; }
.sheet-chart-title, .sheet-h { font-weight: 660; font-stretch: 106%; font-size: 1rem; }
.sheet-chart-stat { color: var(--ink-muted); font-variant-numeric: tabular-nums; font-size: 0.875rem; text-align: right; }
.sheet-note { color: var(--ink-muted); font-size: 0.875rem; margin-top: 4px; max-width: 68ch; }
.sheet-tables { display: grid; grid-template-columns: 1fr 1fr; gap: 26px 36px; }
.sheet-tables > section { min-width: 0; display: grid; gap: 4px; align-content: start; }
.chart { width: 100%; height: auto; overflow: visible; display: block; }
.ch-grid { stroke: var(--rule); stroke-width: 1; }
.ch-tick, .ch-axis, .ch-tag { font: 400 11px var(--font); fill: var(--ink-muted); font-variant-numeric: tabular-nums; }
.ch-axis { font-weight: 560; }
.ch-tag { fill: var(--ink); font-weight: 560; paint-order: stroke; stroke: var(--paper); stroke-width: 4px; stroke-linejoin: round; }
.ln-ref { fill: none; stroke: var(--ink); stroke-width: 3.2; stroke-linejoin: round; stroke-linecap: round; }
.ln-ref.ln-thin { stroke-width: 1.4; stroke-dasharray: 5 4; }
.ln-ij { fill: none; stroke: var(--ink-orange); stroke-width: 1.8; stroke-linejoin: round; stroke-linecap: round; }
.ln-1 { stroke-opacity: 0.72; }
.ln-2 { stroke-opacity: 0.5; }
.ln-3 { stroke-opacity: 0.32; }
.ch-burst { fill: rgb(28 29 32 / 0.07); }
.ch-target { stroke: var(--ink-muted); stroke-width: 1; stroke-dasharray: 3 3; }
.table-scroll { overflow-x: auto; }
.data-table { width: 100%; border-collapse: collapse; font: inherit; font-variant-numeric: tabular-nums; font-size: 0.9375rem; color: var(--ink); }
.data-table th, .data-table td { text-align: left; padding: 9px 16px 9px 0; border-bottom: 1px solid var(--rule); vertical-align: baseline; }
.data-table thead th { font-size: 0.8125rem; font-weight: 400; color: var(--ink-muted); border-bottom: 2px solid var(--ink-muted); white-space: nowrap; }
.data-table tbody th { font-weight: 620; }
.data-table .num { text-align: right; white-space: nowrap; }
.data-table tr > :last-child { padding-right: 0; }
.method { border-top: 2px solid var(--ink); padding-top: 16px; display: grid; grid-template-columns: 1fr 1fr; gap: 14px 36px; color: var(--ink-muted); font-size: 0.9375rem; }
.method h3 { color: var(--ink); font-size: 1rem; font-weight: 660; font-stretch: 106%; margin-bottom: 4px; }
.method ul { margin: 0; padding-left: 1.1em; display: grid; gap: 4px; }
@media (max-width: 760px) {
  .sheet-charts, .sheet-tables, .method, .findings { grid-template-columns: 1fr; }
  .findings > div { padding-left: 0; border-left: 0; border-top: 1px solid var(--rule); }
  .findings > div:first-child { border-top: 0; }
  .sheet-fields { display: grid; grid-template-columns: repeat(2, auto); }
  .sheet-fields > div:nth-child(odd) { padding-left: 0; border-left: 0; }
  .sheet-chart-stat { text-align: left; }
}
</style>
<div class="wrap">
  <div class="brand"><span class="wordmark">IRONJAW</span><span>Measured ${esc(d.generated)} &middot; build ${esc(version)}</span></div>
  <article class="sheet">
    <header class="sheet-head">
      <div>
        <p class="sheet-kind">Test sheet</p>
        <h1 class="sheet-name">Topology Spacemaker</h1>
      </div>
      <dl class="sheet-fields">
        <div><dt>Test cases</dt><dd>${cases}</dd></div>
        <div><dt>Silent key</dt><dd>bit for bit</dd></div>
        <div><dt>Depth dial</dt><dd>within ${d.depth.max.toFixed(2)} dB</dd></div>
        <div><dt>Threshold and ratio</dt><dd>mean ${staticMeanAll} dB off</dd></div>
        <div><dt>Latency</dt><dd>0, up to 10 ms</dd></div>
      </dl>
    </header>
    <div class="sheet-bar">
      <p>Spacemaker is our own design, so it is measured against its own specification: the formula or setting it promises in ink, the plugin on top in orange. Rendered as a VST3 in an offline host at ${d.sr / 1000} kHz with ${d.block}-sample blocks, a fresh instance per case.</p>
      <p class="sheet-legend"><span class="key key-ref"></span>Specification<span class="key key-ij"></span>Measured</p>
    </div>
    <div class="findings">
      <div><h3>The dials mean what they say</h3><p>Depth is the deepest cut, to within ${d.depth.max.toFixed(2)} dB. Attack and release are time constants and measure as set, plus about 2 ms for the detector.</p></div>
      <div><h3>Untouched until the key plays</h3><p>With a silent key the output is the input, bit for bit, at every setting tested, including mid/side, mix and lookahead.</p></div>
      <div><h3>Shaped to the part</h3><p>8 to 48 bands, Tilt, Spread, Mid or Side only, up to 10 ms of lookahead, and a Self key that turns it into a resonance tamer.</p></div>
    </div>
    <div class="sheet-charts">
      ${staticC}
      ${depthC}
      ${attC}
      ${relC}
      ${lookC}
      ${flatC}
      ${bandsC}
      ${spreadC}
      ${tiltC}
      ${selfC}
    </div>
    <div class="sheet-tables">
      <section><h2 class="sheet-h">Pass-through</h2>${transT}
        <p class="sheet-note">Difference between output and input in dB relative to the input, pink noise, stereo, latency compensated by the host.</p></section>
      <section><h2 class="sheet-h">Apply To</h2>${stereoT}
        <p class="sheet-note">Cut in dB at the key tone on each channel, wide stereo noise, Depth 12 dB. Mid or Side leaves the other completely alone.</p></section>
      <section><h2 class="sheet-h">Music</h2>${progT}
        <p class="sheet-note">Average level drop of the whole mix over ten seconds. Spacemaker only touches the bands and moments the vocal occupies, so the overall drop stays small.</p></section>
      <section><h2 class="sheet-h">Processor load</h2>${cpuT}
        <p class="sheet-note">Offline render at 48 kHz with a pink-noise key, one core, this PC. Cost grows with the band count.</p></section>
    </div>
    <div class="method">
      <div><h3>How it was measured</h3><ul>
        <li>The bundled VST3 in an offline host with a stereo sidechain input, one second of silence before each render.</li>
        <li>Settings given as exact normalised parameter values worked out from the real units.</li>
        <li>Cut read from the cross spectrum of input and output (1/24 octave), or from 4 ms windows for timing.</li>
        <li>The specification lines are the gain-computer formula (6 dB soft knee) and the dial values.</li>
      </ul></div>
      <div><h3>Not covered by this sheet</h3><ul>
        <li>Behaviour while a control is being moved. Bands and Lookahead are settings, not automation targets: changing Bands resets the filters and changing Lookahead moves the latency.</li>
        <li>Hosts other than the offline one: Spacemaker has not been tried in a DAW yet.</li>
        <li>Mono tracks and mono keys, and sample rates other than 44.1 and 48 kHz.</li>
      </ul></div>
    </div>
  </article>
</div>
`;
if (html.includes('—')) throw new Error('em dash in sheet copy');
fs.writeFileSync(out, html);
console.log('wrote', out, (html.length / 1024).toFixed(1) + ' KB', cases, 'cases');

// The same sheet for the website (ironjaw-site/src/sheets/spacemaker.html): only the sheet itself, with the site's
// styles and heading levels, plus the headline numbers for the catalogue. Skipped when the site is not next door.
const siteDir = path.join(root, '..', 'ironjaw-site', 'src', 'sheets');
if (fs.existsSync(path.join(siteDir, '..'))) {
  const a = html.indexOf('<article class="sheet">'), b = html.indexOf('</article>', a);
  const inner = html.slice(a + '<article class="sheet">'.length, b)
    .replace('<h1 class="sheet-name">Topology Spacemaker</h1>', '<h3 class="sheet-name">Topology Spacemaker</h3>')
    .replace(/<h2 class="sheet-h">/g, '<h4 class="sheet-h">').replace(/<\/h2>/g, '</h4>')
    .replace(/<h3>/g, '<h4>').replace(/<\/h3>/g, '</h4>')
    .replace('<h4 class="sheet-name">', '<h3 class="sheet-name">').replace('Topology Spacemaker</h4>', 'Topology Spacemaker</h3>');
  fs.mkdirSync(siteDir, { recursive: true });
  fs.writeFileSync(path.join(siteDir, 'spacemaker.html'), `<article class="sheet sheet-spec" id="sheet-spacemaker">${inner}</article>\n`);
  fs.writeFileSync(path.join(siteDir, 'spacemaker.json'), JSON.stringify({
    generated: d.generated, version, cases,
    facts: [['Test cases', String(cases)], ['Silent key', 'bit for bit'], ['Depth dial', `within ${d.depth.max.toFixed(2)} dB`], ['Latency', '0, up to 10 ms']],
  }, null, 2) + '\n');
  console.log('wrote site sheet', path.join(siteDir, 'spacemaker.html'));
}
