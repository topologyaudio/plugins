// node make_media.js <dir> - known signals for the linked-read host test (48 kHz, stereo, 32-bit float WAV):
//   tone.wav    1 kHz sine at -23.0 dBFS in both channels (EBU Tech 3341 case 1: reads -23.0 LUFS)
//   ref.wav     band noise around 250 Hz and around 2 kHz (the reference track for Align and Unmask)
//   alignt.wav  ref, 120 samples (2.5 ms) late and upside down: Align must find +120 samples, inverted
//   unmaskt.wav other band noise around 2 kHz (shared with ref) and 8 kHz (not in ref): Unmask must find
//               the fight at 2 kHz only
//   metert.wav  quiet noise at about -50 dBFS: what the linked Meter's own track carries
const fs = require('fs'), path = require('path');
const dir = process.argv[2];
fs.mkdirSync(dir, { recursive: true });
const SR = 48000, N = SR * 12, DELAY = 120;
let seed = 1;
const rnd = () => { seed ^= seed << 13; seed >>>= 0; seed ^= seed >>> 17; seed ^= seed << 5; seed >>>= 0; return seed / 4294967296 * 2 - 1; };
function bandpass(x, f0, q) {
  // RBJ band-pass (constant 0 dB peak), run twice for a steeper skirt
  const w = 2 * Math.PI * f0 / SR, a = Math.sin(w) / (2 * q), c = Math.cos(w);
  const b0 = a / (1 + a), b2 = -a / (1 + a), a1 = -2 * c / (1 + a), a2 = (1 - a) / (1 + a);
  let y = x;
  for (let pass = 0; pass < 2; pass++) {
    const out = new Float64Array(y.length); let x1 = 0, x2 = 0, y1 = 0, y2 = 0;
    for (let i = 0; i < y.length; i++) { const v = b0 * y[i] + b2 * x2 - a1 * y1 - a2 * y2; x2 = x1; x1 = y[i]; y2 = y1; y1 = v; out[i] = v; }
    y = out;
  }
  return y;
}
const noise = () => Float64Array.from({ length: N }, rnd);
const norm = (x, peak) => { let m = 0; for (const v of x) m = Math.max(m, Math.abs(v)); return x.map((v) => v / m * peak); };
const add = (...xs) => xs[0].map((_, i) => xs.reduce((s, x) => s + x[i], 0));
function write(name, l, r) {
  const n = l.length, data = Buffer.alloc(n * 8);
  for (let i = 0; i < n; i++) { data.writeFloatLE(l[i], i * 8); data.writeFloatLE(r[i], i * 8 + 4); }
  const h = Buffer.alloc(44);
  h.write('RIFF', 0); h.writeUInt32LE(36 + data.length, 4); h.write('WAVE', 8); h.write('fmt ', 12);
  h.writeUInt32LE(16, 16); h.writeUInt16LE(3, 20); h.writeUInt16LE(2, 22); h.writeUInt32LE(SR, 24);
  h.writeUInt32LE(SR * 8, 28); h.writeUInt16LE(8, 32); h.writeUInt16LE(32, 34); h.write('data', 36); h.writeUInt32LE(data.length, 40);
  fs.writeFileSync(path.join(dir, name), Buffer.concat([h, data]));
}
const amp = Math.pow(10, -23 / 20);
const tone = Float64Array.from({ length: N }, (_, i) => amp * Math.sin(2 * Math.PI * 1000 * i / SR));
write('tone.wav', tone, tone);
const ref = norm(add(bandpass(noise(), 250, 1.5), bandpass(noise(), 2000, 1.5)), 0.4);
write('ref.wav', ref, ref);
const alignt = Float64Array.from({ length: N }, (_, i) => (i >= DELAY ? -ref[i - DELAY] : 0));
write('alignt.wav', alignt, alignt);
const unm = norm(add(bandpass(noise(), 2000, 1.5), bandpass(noise(), 8000, 1.5)), 0.4);
write('unmaskt.wav', unm, unm);
const quiet = noise().map((v) => v * 0.003);
write('metert.wav', quiet, quiet);
console.log('media written to', dir);
