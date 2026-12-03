// node tools/spacemaker_lab.js [out.json] - measurements for the Topology Spacemaker test sheet.
// Renders the bundled plugin (target/bundled/Topology Spacemaker.vst3) through the offline VST3 host (IronjawClassics
// vstrender.exe, with a sidechain key input) and checks it against its own specification, not against another
// plugin:
//   transparency  output against input with a silent key, several settings
//   static        cut against key level for three ratios, next to the gain-computer formula
//   depth         measured cut against the Depth dial (loud tone key), plus flatness with a broadband key
//   timing        attack and release time constants measured against the dials
//   lookahead     when the cut starts relative to the key, for three lookahead settings
//   bands         cut shape around a tone key for each band count
//   tilt, spread  how the two shape controls bend the cut
//   stereo        Apply To Mid / Side leaves the other channel alone
//   self          Self key on a noise bed with a resonant tone
//   listen        Delta + Output add back to the input
//   cpu           real-time factor per band count
// Parameters are set as normalised values computed from real units below.
const fs = require('fs'), path = require('path'), os = require('os'), { execFileSync } = require('child_process');
const root = path.join(__dirname, '..');
const ijc = path.join(root, '..', 'IronjawClassics');
const wav = require(path.join(ijc, 'tools', 'wav'));
const host = path.join(ijc, 'build/vstrender_artefacts/Release/vstrender.exe');
const fwd = (p) => p.split(path.sep).join('/');
const PLUG = fwd(path.join(root, 'target/bundled/Topology Spacemaker.vst3'));
const out = process.argv[2] || path.join(root, 'design', 'lab', 'spacemaker.json');
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ijspacemaker-'));
const SR = 44100, BLOCK = 512;

// ---------- parameters ----------
const logn = (v, min, max) => Math.log(v / min) / Math.log(max / min);
const BANDS = [8, 16, 24, 32, 48];
const ratioN = (v) => { const f = Math.log(0.5) / Math.log((4 - 1) / 19); return Math.pow((v - 1) / 19, f); };
const DEF = { depth: 6, thr: -30, ratio: 4, attack: 5, release: 80, look: 0, low: 40, high: 18000, bands: 32, tilt: 0, spread: 25, self: 0, apply: 0, listen: 0, mix: 100, out: 0 };
function params(s) {
  const p = { ...DEF, ...s };
  return {
    Depth: p.depth / 24, Threshold: (p.thr + 60) / 60, Ratio: ratioN(p.ratio), Attack: logn(p.attack, 0.5, 200), Release: logn(p.release, 5, 2000),
    Lookahead: p.look / 10, Low: logn(p.low, 20, 20000), High: logn(p.high, 20, 20000), Bands: BANDS.indexOf(p.bands) / 4, Tilt: (p.tilt + 3) / 6,
    Spread: p.spread / 100, 'Key Source': p.self, 'Apply To': p.apply / 2, Listen: p.listen / 2, Mix: p.mix / 100, Output: (p.out + 12) / 24,
  };
}
// band centres, as dsp::layout
function centres(low = DEF.low, high = DEF.high, n = DEF.bands) {
  const step = Math.log2(high / low) / (n - 1);
  return Array.from({ length: n }, (_, k) => low * Math.pow(2, step * k));
}
const gc = (l, t, r) => { const o = l - t, k = 6; const e = o <= -k / 2 ? 0 : o < k / 2 ? (o + k / 2) ** 2 / (2 * k) : o; return e * (1 - 1 / r); };

// ---------- signals ----------
function rng(seed) {
  let a = seed >>> 0;
  return () => { a = (a + 0x6d2b79f5) >>> 0; let t = a; t = Math.imul(t ^ (t >>> 15), t | 1); t ^= t + Math.imul(t ^ (t >>> 7), t | 61); return ((t ^ (t >>> 14)) >>> 0) / 4294967296 * 2 - 1; };
}
const amp = (db) => Math.pow(10, db / 20);
function pink(n, seed, rmsDb) {
  const r = rng(seed), x = new Float32Array(n);
  let b0 = 0, b1 = 0, b2 = 0, b3 = 0, b4 = 0, b5 = 0, b6 = 0, e = 0;
  for (let i = 0; i < n; i++) {
    const w = r();
    b0 = 0.99886 * b0 + w * 0.0555179; b1 = 0.99332 * b1 + w * 0.0750759; b2 = 0.969 * b2 + w * 0.153852;
    b3 = 0.8665 * b3 + w * 0.3104856; b4 = 0.55 * b4 + w * 0.5329522; b5 = -0.7616 * b5 - w * 0.016898;
    x[i] = b0 + b1 + b2 + b3 + b4 + b5 + b6 + w * 0.5362; b6 = w * 0.115926; e += x[i] * x[i];
  }
  const g = amp(rmsDb) / Math.sqrt(e / n);
  for (let i = 0; i < n; i++) x[i] *= g;
  return x;
}
function sine(n, sr, f, peakDb, from = 0, to = Infinity) {
  const x = new Float32Array(n), a = amp(peakDb);
  for (let i = Math.max(0, Math.round(from * sr)); i < Math.min(n, to * sr); i++) x[i] = a * Math.sin(2 * Math.PI * f * i / sr);
  return x;
}
const add = (...xs) => { const y = new Float32Array(xs[0].length); for (const x of xs) for (let i = 0; i < y.length; i++) y[i] += x[i]; return y; };
const files = new Map();
function file(name, sr, l, r) {
  const key = `${name}_${sr}`;
  if (!files.has(key)) { const p = path.join(tmp, key + '.wav'); wav.write(p, sr, [l, r || l]); files.set(key, { path: fwd(p), ch: [l, r || l], sr }); }
  return files.get(key);
}

// ---------- analysis ----------
function fft(re, im) {
  const n = re.length;
  for (let i = 1, j = 0; i < n; i++) {
    let bit = n >> 1; for (; j & bit; bit >>= 1) j ^= bit; j ^= bit;
    if (i < j) { [re[i], re[j]] = [re[j], re[i]]; [im[i], im[j]] = [im[j], im[i]]; }
  }
  for (let len = 2; len <= n; len <<= 1) {
    const a = -2 * Math.PI / len, wr = Math.cos(a), wi = Math.sin(a);
    for (let i = 0; i < n; i += len) {
      let cr = 1, ci = 0;
      for (let k = 0; k < len / 2; k++) {
        const ur = re[i + k], ui = im[i + k], j = i + k + len / 2;
        const vr = re[j] * cr - im[j] * ci, vi = re[j] * ci + im[j] * cr;
        re[i + k] = ur + vr; im[i + k] = ui + vi; re[j] = ur - vr; im[j] = ui - vi;
        const t = cr * wr - ci * wi; ci = cr * wi + ci * wr; cr = t;
      }
    }
  }
}
const db = (x) => 20 * Math.log10(Math.max(x, 1e-12));
const r1 = (x) => Math.round(x * 10) / 10;
const r2 = (x) => Math.round(x * 100) / 100;
function welch(x, y, sr, t0 = 1, t1 = Infinity) {
  const N = 8192, w = Float64Array.from({ length: N }, (_, i) => 0.5 - 0.5 * Math.cos(2 * Math.PI * i / (N - 1)));
  const sxx = new Float64Array(N / 2), syy = new Float64Array(N / 2), cr = new Float64Array(N / 2), ci = new Float64Array(N / 2);
  const end = Math.min(x.length, y.length, t1 * sr);
  for (let s = Math.round(t0 * sr); s + N <= end; s += N / 2) {
    const xr = new Float64Array(N), xi = new Float64Array(N), yr = new Float64Array(N), yi = new Float64Array(N);
    for (let i = 0; i < N; i++) { xr[i] = x[s + i] * w[i]; yr[i] = y[s + i] * w[i]; }
    fft(xr, xi); fft(yr, yi);
    for (let k = 0; k < N / 2; k++) {
      sxx[k] += xr[k] ** 2 + xi[k] ** 2; syy[k] += yr[k] ** 2 + yi[k] ** 2;
      cr[k] += xr[k] * yr[k] + xi[k] * yi[k]; ci[k] += xr[k] * yi[k] - xi[k] * yr[k];
    }
  }
  return { N, sr, sxx, syy, cr, ci };
}
function gainCurve(w, f0 = 20, f1 = 20000) {
  const f = [], v = [], step = Math.pow(2, 1 / 24), half = Math.pow(2, 1 / 48);
  for (let fc = f0; fc <= f1 * 1.001; fc *= step) {
    const lo = Math.max(1, Math.floor(fc / half * w.N / w.sr)), hi = Math.max(lo, Math.ceil(fc * half * w.N / w.sr));
    let a = 0, b = 0, c = 0;
    for (let k = lo; k <= hi && k < w.N / 2; k++) { a += w.cr[k]; b += w.ci[k]; c += w.sxx[k]; }
    f.push(Math.round(fc * 10) / 10); v.push(r2(db(Math.hypot(a, b) / Math.max(c, 1e-30))));
  }
  return { f, v };
}
function bandGain(w, f0, f1) {
  let a = 0, b = 0;
  for (let k = Math.floor(f0 * w.N / w.sr); k <= Math.ceil(f1 * w.N / w.sr); k++) { a += w.syy[k]; b += w.sxx[k]; }
  return 10 * Math.log10(Math.max(a, 1e-30) / Math.max(b, 1e-30));
}
function rmsDb(x, sr, t0, t1) {
  let e = 0, n = 0;
  for (let i = Math.round(t0 * sr); i < Math.min(x.length, Math.round(t1 * sr)); i++, n++) e += x[i] * x[i];
  return 10 * Math.log10(Math.max(e / Math.max(n, 1), 1e-30));
}
function nullDepth(a, b, rel, sr, t0 = 0) {
  let e = 0, s = 0, pk = 0;
  const n = Math.min(a[0].length, b[0].length, rel[0].length);
  for (let c = 0; c < 2; c++) for (let i = Math.round(t0 * sr); i < n; i++) { const d = a[c][i] - b[c][i]; e += d * d; s += rel[c][i] ** 2; pk = Math.max(pk, Math.abs(d)); }
  return { null: e === 0 ? -200 : r1(Math.max(-200, 10 * Math.log10(e / Math.max(s, 1e-30)))), peak: pk === 0 ? -200 : r1(Math.max(-200, db(pk))) };
}

// ---------- host ----------
function render(sr, cases, tag = 'r') {
  const jobs = cases.map((c) => ({ in: c.main.path, key: c.key.path, out: fwd(path.join(tmp, `${tag}_${sr}_${c.id}.wav`)), reset: true, params: params(c.set) }));
  const jf = path.join(tmp, `jobs_${tag}_${sr}.json`);
  fs.writeFileSync(jf, JSON.stringify({ plugin: PLUG, sr, block: BLOCK, preroll: 1.0, sidechain: true, jobs }));
  const t0 = process.hrtime.bigint();
  const echo = execFileSync(host, ['run', jf], { encoding: 'utf8', maxBuffer: 1 << 26 });
  const ms = Number(process.hrtime.bigint() - t0) / 1e6;
  const lat = [...echo.matchAll(/lat=(\d+)/g)].map((m) => +m[1]);
  const res = {};
  cases.forEach((c, i) => { res[c.id] = { case: c, y: wav.read(jobs[i].out).ch, lat: lat[i] }; });
  res._ms = ms;
  return res;
}

// ---------- signals at 44.1 kHz ----------
const F = centres(), FB = F[16];   // a band centre near 1 kHz
const n3 = 3 * SR, n4 = 4 * SR;
const S = {
  pink: file('pink', SR, pink(n4, 11, -18)),
  pinkWide: file('pink_wide', SR, pink(n4, 11, -18), pink(n4, 23, -18)),
  pinkKey: file('pink_key', SR, pink(n4, 37, -18)),
  silence: file('silence', SR, new Float32Array(n4)),
  toneKey: file('tone_key', SR, sine(n4, SR, FB, -6)),
  tone: file('tone', SR, sine(n4, SR, FB, -12)),
  burst: file('burst', SR, sine(n4, SR, FB, -6, 1, 1.5)),
};
const cases = [];
const C = (id, main, key, set) => cases.push({ id, main, key, set });

const TRANSP = [['Defaults', {}], ['Depth 24 dB, 48 bands', { depth: 24, bands: 48 }], ['Lookahead 5 ms', { look: 5 }], ['Apply To Mid, Mix 50 %', { apply: 1, mix: 50 }], ['Apply To Side, Output 0 dB', { apply: 2 }]];
TRANSP.forEach(([, set], i) => C(`transp_${i}`, S.pinkWide, S.silence, set));

const LEVELS = Array.from({ length: 31 }, (_, i) => -60 + 2 * i), RATIOS = [2, 4, 20];
for (const r of RATIOS) for (const l of LEVELS) C(`static_${r}_${l}`, S.pink, file(`tone_${l}`, SR, sine(n4, SR, FB, l)), { depth: 24, thr: -30, ratio: r, spread: 0 });

const DEPTHS = [0, 3, 6, 9, 12, 15, 18, 21, 24];
for (const d of DEPTHS) C(`depth_${d}`, S.pink, S.toneKey, { depth: d, thr: -60, ratio: 20, spread: 0 });
for (const d of [6, 12]) C(`flat_${d}`, S.pink, S.pinkKey, { depth: d, thr: -60, ratio: 20, spread: 0 });

const TIMING = [['attack', 2], ['attack', 10], ['attack', 50], ['release', 50], ['release', 200], ['release', 800]];
TIMING.forEach(([k, v], i) => C(`timing_${i}`, S.tone, S.burst, { depth: 12, thr: -40, ratio: 20, spread: 0, attack: k === 'attack' ? v : 2, release: k === 'release' ? v : 50 }));
const LOOK = [0, 5, 10];
LOOK.forEach((l) => C(`look_${l}`, S.tone, S.burst, { depth: 12, thr: -40, ratio: 20, spread: 0, attack: 2, release: 50, look: l }));

BANDS.forEach((b) => C(`bands_${b}`, S.pink, file(`tone_key_1k`, SR, sine(n4, SR, 1000, -6)), { depth: 12, thr: -20, ratio: 20, spread: 0, bands: b }));
[-3, 0, 3].forEach((t) => C(`tilt_${t}`, S.pink, S.pinkKey, { depth: 9, thr: -60, ratio: 20, spread: 0, tilt: t }));
[0, 50, 100].forEach((s) => C(`spread_${s}`, S.pink, file(`tone_key_1k`, SR, sine(n4, SR, 1000, -6)), { depth: 12, thr: -20, ratio: 20, spread: s, bands: 48 }));
[0, 1, 2].forEach((a) => C(`stereo_${a}`, S.pinkWide, S.toneKey, { depth: 12, thr: -20, ratio: 20, spread: 0, apply: a }));

const RES = 2500, resonant = file('resonant', SR, add(pink(n4, 51, -24), sine(n4, SR, RES, -14)));
C('self_off', resonant, S.silence, { self: 1, depth: 0 });
C('self_on', resonant, S.silence, { self: 1, depth: 9, thr: -30, ratio: 8, spread: 0, bands: 48 });
C('listen_out', S.pink, S.pinkKey, { depth: 9, thr: -50, look: 3 });
C('listen_delta', S.pink, S.pinkKey, { depth: 9, thr: -50, look: 3, listen: 1 });
C('listen_key', S.pink, S.pinkKey, { listen: 2, low: 100, high: 8000 });

const mixF = path.join(ijc, 'test/signals/prog_mix.wav'), leadF = path.join(ijc, 'test/signals/prog_lead.wav');
const prog = (p) => ({ path: fwd(p), ch: wav.read(p).ch });
const mix = prog(mixF), lead = prog(leadF);
const PROGRAM = [['Defaults (6 dB, -30 dB, 4:1)', {}], ['Depth 12 dB, threshold -40 dB', { depth: 12, thr: -40 }], ['Apply To Mid, lookahead 5 ms, spread 60 %', { depth: 9, thr: -36, apply: 1, look: 5, spread: 60 }]];
PROGRAM.forEach(([, set], i) => C(`program_${i}`, mix, lead, set));

console.log(`rendering ${cases.length} cases at ${SR} Hz ...`);
const R = render(SR, cases);
const y0 = (id) => R[id].y[0];
const data = { generated: new Date().toISOString().slice(0, 10), sr: SR, block: BLOCK, bandHz: r1(FB) };

// transparency
data.transparency = TRANSP.map(([label], i) => ({ label, lat: R[`transp_${i}`].lat, ...nullDepth(R[`transp_${i}`].y, S.pinkWide.ch, S.pinkWide.ch, SR) }));

// static curves: cut at the tone frequency
const cutAt = (id, f, t0 = 1, t1 = Infinity, main) => r2(-bandGain(welch((main || R[id].case.main.ch)[0], y0(id), SR, t0, t1), f / 1.03, f * 1.03));
data.static = RATIOS.map((r) => {
  const meas = LEVELS.map((l) => cutAt(`static_${r}_${l}`, FB)), want = LEVELS.map((l) => r2(Math.min(24, gc(l, -30, r))));
  const errs = meas.map((m, i) => Math.abs(m - want[i]));
  return { ratio: r, x: LEVELS, meas, want, err: r2(errs.reduce((a, b) => a + b, 0) / errs.length), max: r2(Math.max(...errs)) };
});

// depth
data.depth = { x: DEPTHS, meas: DEPTHS.map((d) => cutAt(`depth_${d}`, FB)) };
data.depth.max = r2(Math.max(...DEPTHS.map((d, i) => Math.abs(data.depth.meas[i] - d))));
data.flat = [6, 12].map((d) => {
  const g = gainCurve(welch(S.pink.ch[0], y0(`flat_${d}`), SR), 20, 20000);
  const inner = g.f.map((f, i) => [f, g.v[i]]).filter(([f]) => f >= 80 && f <= 9000).map(([, v]) => v);
  return { depth: d, f: g.f, v: g.v, mean: r2(-inner.reduce((a, b) => a + b, 0) / inner.length), ripple: r2(Math.max(...inner) - Math.min(...inner)) };
});

// timing: per-window cut of the main tone, 4 ms windows every 1 ms
function cutEnv(id) {
  const x = R[id].case.main.ch[0], y = y0(id), win = Math.round(0.004 * SR), hop = Math.round(0.001 * SR), t = [], v = [];
  for (let s = Math.round(0.95 * SR); s + win <= Math.round(3.3 * SR); s += hop) {
    let e = 0, e0 = 0; for (let k = s; k < s + win; k++) { e += y[k] * y[k]; e0 += x[k] * x[k]; }
    t.push(r1((s + win / 2) / SR * 1000 - 1000)); v.push(r2(-10 * Math.log10(Math.max(e, 1e-30) / e0)));
  }
  return { t, v };
}
data.timing = TIMING.map(([kind, dial], i) => {
  const e = cutEnv(`timing_${i}`), at = (ms) => e.v[e.t.findIndex((x) => x >= ms)];
  let meas;
  if (kind === 'attack') {
    const full = at(490), k = e.t.findIndex((x, j) => x >= 0 && e.v[j] >= full * (1 - Math.exp(-1)));
    meas = r1(e.t[k]);
  } else {
    const start = at(500), k = e.t.findIndex((x, j) => x >= 500 && e.v[j] <= start * Math.exp(-1));
    meas = r1(e.t[k] - 500);
  }
  return { kind, dial, meas, t: e.t, v: e.v };
});
data.lookahead = LOOK.map((l) => {
  const e = cutEnv(`look_${l}`), k = e.t.findIndex((x, j) => e.v[j] >= 1);
  return { look: l, lat: R[`look_${l}`].lat, onset: r1(e.t[k]), t: e.t, v: e.v };
});

// shapes
const curve = (id, key, f0 = 100, f1 = 10000) => gainCurve(welch(R[id].case.main.ch[0], y0(id), SR), f0, f1);
data.bands = BANDS.map((b) => ({ bands: b, ...curve(`bands_${b}`, 'pink', 100, 10000) }));
data.tilt = [-3, 0, 3].map((t) => ({ tilt: t, ...curve(`tilt_${t}`, 'pink', 20, 20000) }));
data.spread = [0, 50, 100].map((s) => ({ spread: s, ...curve(`spread_${s}`, 'pink', 100, 10000) }));

// stereo: cut at the key tone on L, R, M, S
data.stereo = [0, 1, 2].map((a) => {
  const id = `stereo_${a}`, x = S.pinkWide.ch, y = R[id].y;
  const ms = (c) => [c[0].map((v, k) => 0.5 * (v + c[1][k])), c[0].map((v, k) => 0.5 * (v - c[1][k]))];
  const [xm, xs] = ms(x), [ym, ys] = ms(y);
  const g = (a2, b2) => r2(-bandGain(welch(a2, b2, SR), FB / 1.03, FB * 1.03));
  return { apply: ['Stereo', 'Mid', 'Side'][a], left: g(x[0], y[0]), right: g(x[1], y[1]), mid: g(xm, ym), side: g(xs, ys) };
});

// self key on a resonance
{
  const x = resonant.ch[0], w = welch(x, y0('self_on'), SR, 1);
  const g = (f0, f1) => r2(-bandGain(w, f0, f1));
  const curveSelf = gainCurve(w, 100, 10000);
  data.self = { tone: RES, toneCut: g(RES / 1.02, RES * 1.02), around: g(RES / 1.5, RES / 1.15), above: g(RES * 1.15, RES * 1.5), low: g(100, 1000), f: curveSelf.f, v: curveSelf.v };
}

// listen modes
{
  const o = R.listen_out.y, d = R.listen_delta.y, sum = [o[0].map((v, i) => v + d[0][i]), o[1].map((v, i) => v + d[1][i])];
  data.delta = nullDepth(sum, S.pink.ch, S.pink.ch, SR);
  const g = gainCurve(welch(S.pinkKey.ch[0], y0('listen_key'), SR), 20, 20000);
  data.keyListen = { f: g.f, v: g.v };
}

data.program = PROGRAM.map(([label], i) => {
  const id = `program_${i}`, x = mix.ch[0];
  return { label, cut: r2(rmsDb(x, SR, 0.5, 10) - rmsDb(y0(id), SR, 0.5, 10)), lat: R[id].lat };
});

// ---------- cpu: 60 s of pink with a pink key, per band count, minus a 1 s render ----------
{
  const sr = 48000, long = file('cpu_long', sr, pink(60 * sr, 3, -18)), keyL = file('cpu_key', sr, pink(60 * sr, 5, -18));
  const short = file('cpu_short', sr, pink(sr, 3, -18)), keyS = file('cpu_keys', sr, pink(sr, 5, -18));
  data.cpu = [8, 32, 48].map((b) => {
    const set = { depth: 9, thr: -50, bands: b };
    const tl = render(sr, [{ id: 'l', main: long, key: keyL, set }], `cpuL${b}`)._ms;
    const ts = render(sr, [{ id: 's', main: short, key: keyS, set }], `cpuS${b}`)._ms;
    const sec = (tl - ts) / 1000;
    return { bands: b, seconds: r2(sec), realtime: Math.round(59 / sec) };
  });
}

fs.mkdirSync(path.dirname(out), { recursive: true });
fs.writeFileSync(out, JSON.stringify(data));
fs.rmSync(tmp, { recursive: true, force: true });

data.transparency.forEach((t) => console.log(`transparency ${t.label.padEnd(28)} ${t.null} dB  peak ${t.peak} dBFS  latency ${t.lat}`));
data.static.forEach((s) => console.log(`static ${s.ratio}:1  mean err ${s.err} max ${s.max} dB\n   meas ${s.meas.join(' ')}\n   want ${s.want.join(' ')}`));
console.log(`depth  ${data.depth.meas.join(' ')}  max err ${data.depth.max}`);
data.flat.forEach((f) => console.log(`flat depth ${f.depth}: mean cut ${f.mean} dB, ripple ${f.ripple} dB (80 Hz - 9 kHz)`));
data.timing.forEach((t) => console.log(`timing ${t.kind} dial ${t.dial} ms -> ${t.meas} ms`));
data.lookahead.forEach((l) => console.log(`lookahead ${l.look} ms: latency ${l.lat}, cut passes 1 dB at ${l.onset} ms`));
data.bands.forEach((b) => console.log(`bands ${b.bands}: deepest ${Math.min(...b.v)} dB`));
data.tilt.forEach((t) => console.log(`tilt ${t.tilt}: 100 Hz ${t.v[t.f.findIndex((f) => f >= 100)]}  1k ${t.v[t.f.findIndex((f) => f >= 1000)]}  8k ${t.v[t.f.findIndex((f) => f >= 8000)]}`));
data.spread.forEach((s) => { const w = s.f.filter((f, i) => s.v[i] <= -3); console.log(`spread ${s.spread}: -3 dB width ${w.length ? r1(Math.log2(w[w.length - 1] / w[0])) : 0} oct`); });
data.stereo.forEach((s) => console.log(`stereo ${s.apply}: L ${s.left} R ${s.right} M ${s.mid} S ${s.side}`));
console.log('self', JSON.stringify({ ...data.self, f: undefined, v: undefined }));
console.log('delta + output vs input', data.delta);
data.program.forEach((p) => console.log(`program ${p.label}: cut ${p.cut} dB  lat ${p.lat}`));
data.cpu.forEach((c) => console.log(`cpu ${c.bands} bands: 59 s in ${c.seconds} s = ${c.realtime}x real time`));
console.log('wrote', out, (fs.statSync(out).size / 1024).toFixed(1) + ' KB');
