// node tools/lab_data.js [out.json] - measurement data for the website's test-results charts.
// For one representative setting per plugin it renders the IronjawClassics test signals through ij-render and
// compares them with the stored reference renders (the same ones the scoreboard uses):
//   fr     small-signal frequency response from noise_-30 (Welch H = Sxy/Sxx, 1/6-octave points)
//   curve  static input/output curve from levels_1k (1 kHz steps -60..+6 dBFS)
//   harm   harmonics H2..H8 (dBc) of the -6 dBFS 1 kHz step
//   env    output envelope around the 0.2 s burst of `bursts` (attack + release)
// plus per-case Level / Character scores from the Rust scoreboard logs (build/tmp/score_rs_<m>.log).
const fs = require('fs'), path = require('path'), os = require('os'), { execFileSync } = require('child_process');
const root = path.join(__dirname, '..');
const ij = path.join(root, '..', 'IronjawClassics');
const render = path.join(root, 'target/release/ij-render.exe');
const out = process.argv[2] || path.join(root, '..', 'ironjaw-site', 'src', 'lab-data.json');
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ijlab-'));
const SR = 44100;

// One representative setting per plugin (setting names come from the reference folder's test configs).
const MAP = JSON.parse(fs.readFileSync(path.join(ij, 'test/scoreboard-map.json'), 'utf8'));
const SHOW = [
  ['g-bus', 't-10_r4_a1_auto', 'Threshold -10 dB, 4:1, 1 ms attack, auto release'],
  ['p-eq-1a', 'lf100_b8_a6', '100 Hz boost 8 and atten 6 (the low-end trick)'],
  ['fet-76', 'r4_a3_r7_in-24', '4:1, attack 3, release 7, input driven'],
  ['opto-2a', 'pr60_g50', 'Peak Reduction 60, Gain 50, Compress'],
  ['vca-2500', 't-10_r4_a1_r0.2_hard_norm_ff', 'Threshold -10 dB, 4:1, 1 ms, 0.2 s, hard knee, feed-forward'],
  ['tape-800', '15_456_cal6_in14.4', '15 IPS, 456 tape, +6 cal, input driven +14.4 dB'],
].map(([slug, setting, label]) => [slug, MAP[slug].board, MAP[slug].cfg, MAP[slug].tag || MAP[slug].cfg, setting, label]);

function readWav(file) {
  const b = fs.readFileSync(file);
  let pos = 12, fmt = null;
  while (pos + 8 <= b.length) {
    const id = b.toString('ascii', pos, pos + 4), sz = b.readUInt32LE(pos + 4);
    if (id === 'fmt ') fmt = { ch: b.readUInt16LE(pos + 10), bits: b.readUInt16LE(pos + 22), tag: b.readUInt16LE(pos + 8) };
    if (id === 'data') {
      const n = sz / 4 / fmt.ch, d = new Float32Array(b.buffer.slice(b.byteOffset + pos + 8, b.byteOffset + pos + 8 + sz));
      const L = new Float32Array(n); for (let i = 0; i < n; i++) L[i] = d[i * fmt.ch];
      return L;
    }
    pos += 8 + sz + (sz & 1);
  }
  throw new Error('no data in ' + file);
}

function fft(re, im) {   // in-place radix-2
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
const hann = (n) => Float64Array.from({ length: n }, (_, i) => 0.5 - 0.5 * Math.cos(2 * Math.PI * i / (n - 1)));
const db = (x) => 20 * Math.log10(Math.max(x, 1e-12));
const r1 = (x) => Math.round(x * 10) / 10;

function freqResponse(x, y) {
  const N = 8192, w = hann(N), sxx = new Float64Array(N / 2), sxyr = new Float64Array(N / 2), sxyi = new Float64Array(N / 2);
  for (let s = SR; s + N <= Math.min(x.length, y.length); s += N / 2) {   // skip the first second
    const xr = new Float64Array(N), xi = new Float64Array(N), yr = new Float64Array(N), yi = new Float64Array(N);
    for (let i = 0; i < N; i++) { xr[i] = x[s + i] * w[i]; yr[i] = y[s + i] * w[i]; }
    fft(xr, xi); fft(yr, yi);
    for (let k = 0; k < N / 2; k++) { sxx[k] += xr[k] ** 2 + xi[k] ** 2; sxyr[k] += xr[k] * yr[k] + xi[k] * yi[k]; sxyi[k] += xr[k] * yi[k] - xi[k] * yr[k]; }
  }
  const f = [], v = [];
  for (let fc = 20; fc <= 20000 * 1.01; fc *= Math.pow(2, 1 / 6)) {
    const lo = Math.max(1, Math.floor(fc / Math.pow(2, 1 / 12) * N / SR)), hi = Math.max(lo, Math.ceil(fc * Math.pow(2, 1 / 12) * N / SR));
    let a = 0, b = 0, c = 0;
    for (let k = lo; k <= hi && k < N / 2; k++) { a += sxyr[k]; b += sxyi[k]; c += sxx[k]; }
    f.push(Math.round(fc)); v.push(r1(db(Math.hypot(a, b) / Math.max(c, 1e-30))));
  }
  return { f, v };
}

function staticCurve(y) {
  const seg = Math.round(0.5 * SR), lv = [], v = [];
  for (let k = 0, d = -60; d <= 6 + 1e-9; d += 2, k++) {
    let e = 0, n = 0;
    for (let i = k * seg + Math.round(0.3 * seg); i < k * seg + Math.round(0.9 * seg); i++, n++) e += y[i] * y[i];
    lv.push(d); v.push(r1(db(Math.sqrt(e / n) * Math.SQRT2)));   // peak-equivalent dBFS of the sine
  }
  return { in: lv, v };
}

function harmonics(y) {
  const seg = Math.round(0.5 * SR), k0 = (-6 + 60) / 2, N = 16384, s = k0 * seg + Math.round(0.1 * SR), w = hann(N);
  const re = new Float64Array(N), im = new Float64Array(N);
  for (let i = 0; i < N; i++) re[i] = y[s + i] * w[i];
  fft(re, im);
  const peak = (f) => { const c = Math.round(f * N / SR); let m = 0; for (let k = c - 4; k <= c + 4; k++) m = Math.max(m, Math.hypot(re[k], im[k])); return m; };
  const h1 = peak(1000);
  return [2, 3, 4, 5, 6, 7, 8].map((h) => r1(Math.max(-120, db(peak(1000 * h) / h1))));
}

function envelope(y) {
  const t0 = 1.95, t1 = 3.05, hop = Math.round(0.004 * SR), win = Math.round(0.004 * SR), t = [], v = [];
  for (let s = Math.round(t0 * SR); s + win <= Math.round(t1 * SR); s += hop) {
    let e = 0; for (let i = s; i < s + win; i++) e += y[i] * y[i];
    t.push(Math.round((s / SR - t0) * 1000)); v.push(r1(db(Math.sqrt(e / win) * Math.SQRT2)));
  }
  return { t, v };
}

function scores(key) {
  const f = path.join(ij, 'build/tmp', `score_rs_${key}.log`);
  const rows = fs.readFileSync(f, 'utf8').split('\n').filter((l) => /^\s+match/.test(l)).map((l) => { const p = l.trim().split(/\s+/); return [+p[1], +p[3]]; });
  const mean = (i) => r1(rows.reduce((a, r) => a + r[i], 0) / rows.length);
  return { cases: rows.length, level: mean(0), character: mean(1), levelPass: rows.filter((r) => r[0] >= 90).length, charPass: rows.filter((r) => r[1] >= 90).length, perCase: rows };
}

const meanAbs = (a, b) => r1(a.reduce((s, x, i) => s + Math.abs(x - b[i]), 0) / a.length);
const data = { generated: new Date().toISOString().slice(0, 10), plugins: {} };
for (const [slug, key, cfgName, tag, setting, label] of SHOW) {
  const cfg = JSON.parse(fs.readFileSync(path.join(ij, 'test/configs', cfgName + '.json'), 'utf8'));
  const knobs = Object.entries({ ...cfg.candBase, ...cfg.settings[setting].cand }).map(([k, v]) => `${k}=${v}`);
  const voicing = fs.existsSync(path.join(ij, 'test/fits', tag + '.txt')) ? ['@' + path.join(ij, 'test/fits', tag + '.txt')] : [];
  const get = (sig) => {
    const o = path.join(tmp, `${slug}_${sig}.wav`);
    execFileSync(render, [cfg.model, path.join(ij, 'test/signals', sig + '.wav'), o, ...knobs, ...voicing], { cwd: ij });
    return { ref: readWav(path.join(ij, 'test/ref', cfgName, setting, sig + '.wav')), ij: readWav(o), x: readWav(path.join(ij, 'test/signals', sig + '.wav')) };
  };
  const n = get('noise_-30'), l = get('levels_1k'), b = get('bursts');
  const fr = { f: freqResponse(n.x, n.ref).f, ref: freqResponse(n.x, n.ref).v, ij: freqResponse(n.x, n.ij).v };
  const cr = staticCurve(l.ref), ci = staticCurve(l.ij);
  const er = envelope(b.ref), ei = envelope(b.ij);
  const hr = harmonics(l.ref), hi = harmonics(l.ij);
  data.plugins[slug] = {
    setting: label,
    ...scores(key),
    fr: { ...fr, err: meanAbs(fr.ref, fr.ij) },
    curve: { in: cr.in, ref: cr.v, ij: ci.v, err: meanAbs(cr.v, ci.v) },
    harm: { n: [2, 3, 4, 5, 6, 7, 8], ref: hr, ij: hi },
    env: { t: er.t, ref: er.v, ij: ei.v, err: meanAbs(er.v, ei.v) },
  };
  const p = data.plugins[slug];
  console.log(`${slug.padEnd(9)} cases ${p.cases}  L ${p.level} C ${p.character}  fr ±${p.fr.err} dB  curve ±${p.curve.err} dB  env ±${p.env.err} dB  H2 ${hr[0]}/${hi[0]}  H3 ${hr[1]}/${hi[1]}`);
}
fs.writeFileSync(out, JSON.stringify(data));
fs.rmSync(tmp, { recursive: true, force: true });
console.log('wrote', out, (fs.statSync(out).size / 1024).toFixed(1) + ' KB');
