// node analyze.js [pattern...] - for each rendered Bed stem, the level while the Key track's tone is on and while
// it is off (the tone is on for the first half of every second), and how far the linked dial moved it.
const fs = require('fs'), path = require('path');
function read(file) {
  const b = fs.readFileSync(file);
  let p = 12, fmt = null, data = null;
  while (p + 8 <= b.length) {
    const id = b.toString('ascii', p, p + 4), n = b.readUInt32LE(p + 4);
    if (id === 'fmt ') fmt = { ch: b.readUInt16LE(p + 10), sr: b.readUInt32LE(p + 12), bits: b.readUInt16LE(p + 22) };
    if (id === 'data') { data = b.subarray(p + 8, p + 8 + n); break; }
    p += 8 + n + (n & 1);
  }
  const bytes = fmt.bits / 8, frames = Math.floor(data.length / (bytes * fmt.ch)), x = new Float64Array(frames);
  for (let i = 0; i < frames; i++) x[i] = data.readIntLE(i * bytes * fmt.ch, bytes) / 2 ** (fmt.bits - 1); // left channel
  return { sr: fmt.sr, x };
}
const db = (v) => (v > 1e-9 ? 20 * Math.log10(v) : -180);
function rms(x, a, b) { let s = 0; for (let i = a; i < b; i++) s += x[i] * x[i]; return Math.sqrt(s / Math.max(1, b - a)); }
const out = path.join(__dirname, 'out');
const dry = read(path.join(out, 'Bed-dry.wav'));
for (const pat of process.argv.slice(2).length ? process.argv.slice(2) : ['dry', 'link']) {
  const f = path.join(out, `Bed-${pat}.wav`);
  if (!fs.existsSync(f)) { console.log(pat, 'missing'); continue; }
  const w = read(f), sr = w.sr;
  // settled part of each half second: 150..450 ms after the tone switches
  let on = [], off = [], gOn = [], gOff = [];
  for (let s = 1; s < 8; s++) {
    const a = Math.round((s + 0.15) * sr), b = Math.round((s + 0.45) * sr), c = Math.round((s + 0.65) * sr), d = Math.round((s + 0.95) * sr);
    on.push(rms(w.x, a, b)); off.push(rms(w.x, c, d));
    gOn.push(db(rms(w.x, a, b)) - db(rms(dry.x, a, b))); gOff.push(db(rms(w.x, c, d)) - db(rms(dry.x, c, d)));
  }
  const avg = (v) => v.reduce((p, q) => p + q, 0) / v.length;
  console.log(`${pat.padEnd(9)} tone on ${db(avg(on)).toFixed(1)} dBFS, tone off ${db(avg(off)).toFixed(1)} dBFS | gain against dry: on ${avg(gOn).toFixed(2)} dB (min ${Math.min(...gOn).toFixed(2)}, max ${Math.max(...gOn).toFixed(2)}), off ${avg(gOff).toFixed(2)} dB (min ${Math.min(...gOff).toFixed(2)}, max ${Math.max(...gOff).toFixed(2)})`);
  // how quickly the gain follows the tone: first 10 ms window after each switch-on that is within 1 dB of the settled gain
  const step = Math.round(0.01 * sr), lags = [];
  for (let s = 1; s < 8; s++) {
    for (let k = -10; k < 40; k++) {
      const a = Math.round(s * sr) + k * step;
      if (db(rms(w.x, a, a + step)) - db(rms(dry.x, a, a + step)) > (avg(gOn) + avg(gOff)) / 2) { lags.push(k * 10); break; }
    }
  }
  if (avg(gOn) - avg(gOff) > 1) console.log(`          depth ${(avg(gOn) - avg(gOff)).toFixed(2)} dB; gain passes its halfway point ${lags.join(', ')} ms after each tone start`);
}
