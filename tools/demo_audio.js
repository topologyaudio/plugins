// node tools/demo_audio.js - dry / processed listening clips for the website's A/B players.
// Each clip is one of the IronjawClassics program excerpts rendered through ij-render with the plugin's own
// defaults (no voicing file: this is what the shipped plugin does). The processed clip is level matched to the
// dry one (RMS), so the comparison is about tone and movement, not loudness. Writes MP3s to
// ironjaw-site/public/audio and their labels to ironjaw-site/src/audio.json. Needs ffmpeg on PATH.
const fs = require('fs'), path = require('path'), os = require('os'), { execFileSync } = require('child_process');
const root = path.join(__dirname, '..');
const ij = path.join(root, '..', 'IronjawClassics');
const site = path.join(root, '..', 'ironjaw-site');
const render = path.join(root, 'target/release/ij-render.exe');
const outDir = path.join(site, 'public', 'audio');
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ijdemo-'));
fs.rmSync(outDir, { recursive: true, force: true });
fs.mkdirSync(outDir, { recursive: true });
const SR = 44100, START = 1.0, LEN = 8.0, FADE = 0.02;

// slug, model, signal, what the listener hears it on, knobs, plain-language setting
const DEMOS = [
  ["g-bus", "gbus", "prog_mix", "Full mix", ["thresh=10", "ratio=4", "attack=10", "release=0", "makeup=0"], "Threshold +10, 4:1, 10 ms attack, auto release: about 4 dB of gain reduction"],
  ["p-eq-1a", "peq1a", "prog_mix", "Full mix", ["lf=60", "lfboost=5", "lfatten=3", "hf=10", "hfboost=4", "hfq=5"], "60 Hz boost 5 with atten 3, 10 kHz boost 4"],
  ["fet-76", "fet76", "prog_drums", "Drums", ["input=-28.8", "output=-14.4", "attack=3", "release=7", "ratio=420"], "All-buttons mode, input 4, output 7, attack 3, release 7"],
  ["opto-2a", "opto2a", "prog_bass", "Bass", ["pr=60", "gain=50", "limit=0"], "Peak Reduction 60, Gain 50, Compress"],
  ["vca-2500", "api2500", "prog_drums", "Drums", ["thresh=10", "ratio=4", "attack=3", "release=0.2", "knee=1", "thrust=2", "fb=0"], "Threshold +10 dB, 4:1, 3 ms attack, 0.2 s release, medium knee, Thrust loud: about 5 dB of gain reduction"],
  ["tape-800", "tape800", "prog_mix", "Full mix", ["input=6", "ips=15", "tape=456", "cal=6", "ccir=0"], "15 IPS, 456 tape, input +6 dB"],
];

function readStereo(file) {
  const b = fs.readFileSync(file);
  let pos = 12, ch = 2;
  while (pos + 8 <= b.length) {
    const id = b.toString('ascii', pos, pos + 4), sz = b.readUInt32LE(pos + 4);
    if (id === 'fmt ') ch = b.readUInt16LE(pos + 10);
    if (id === 'data') {
      const d = new Float32Array(b.buffer.slice(b.byteOffset + pos + 8, b.byteOffset + pos + 8 + sz)), n = d.length / ch;
      const L = new Float32Array(n), R = new Float32Array(n);
      for (let i = 0; i < n; i++) { L[i] = d[i * ch]; R[i] = d[i * ch + (ch > 1 ? 1 : 0)]; }
      return [L, R];
    }
    pos += 8 + sz + (sz & 1);
  }
  throw new Error('no data in ' + file);
}
function cut([L, R]) {
  const a = Math.round(START * SR), n = Math.round(LEN * SR), f = Math.round(FADE * SR);
  const l = L.slice(a, a + n), r = R.slice(a, a + n);
  for (let i = 0; i < f; i++) { const g = i / f; l[i] *= g; r[i] *= g; l[n - 1 - i] *= g; r[n - 1 - i] *= g; }
  return [l, r];
}
const rms = ([l, r]) => { let e = 0; for (let i = 0; i < l.length; i++) e += l[i] * l[i] + r[i] * r[i]; return Math.sqrt(e / (2 * l.length)); };
const peak = ([l, r]) => { let m = 0; for (let i = 0; i < l.length; i++) m = Math.max(m, Math.abs(l[i]), Math.abs(r[i])); return m; };
const scale = ([l, r], g) => [l.map((v) => v * g), r.map((v) => v * g)];
function writeMp3([l, r], file) {
  const n = l.length, buf = Buffer.alloc(44 + n * 4), wav = path.join(tmp, path.basename(file) + '.wav');
  buf.write('RIFF', 0); buf.writeUInt32LE(36 + n * 4, 4); buf.write('WAVEfmt ', 8); buf.writeUInt32LE(16, 16); buf.writeUInt16LE(1, 20);
  buf.writeUInt16LE(2, 22); buf.writeUInt32LE(SR, 24); buf.writeUInt32LE(SR * 4, 28); buf.writeUInt16LE(4, 32); buf.writeUInt16LE(16, 34);
  buf.write('data', 36); buf.writeUInt32LE(n * 4, 40);
  const q = (v) => Math.max(-32768, Math.min(32767, Math.round(v * 32767)));
  for (let i = 0; i < n; i++) { buf.writeInt16LE(q(l[i]), 44 + i * 4); buf.writeInt16LE(q(r[i]), 46 + i * 4); }
  fs.writeFileSync(wav, buf);
  execFileSync('ffmpeg', ['-loglevel', 'error', '-y', '-i', wav, '-c:a', 'libmp3lame', '-b:a', '160k', file]);
}
const db = (x) => 20 * Math.log10(Math.max(x, 1e-9));

const out = {};
const dryDone = new Set();
for (const [slug, model, sig, on, knobs, setting] of DEMOS) {
  const src = path.join(ij, 'test/signals', sig + '.wav'), wetWav = path.join(tmp, slug + '.wav');
  execFileSync(render, [model, src, wetWav, ...knobs]);
  let dry = cut(readStereo(src)), wet = cut(readStereo(wetWav));
  const match = rms(dry) / rms(wet);                       // level match processed to dry
  wet = scale(wet, match);
  const head = 0.89 / Math.max(peak(dry), peak(wet), 0.89); // shared headroom so neither clip clips
  dry = scale(dry, head); wet = scale(wet, head);
  const dryFile = `dry-${sig}.mp3`, wetFile = `${slug}.mp3`;
  if (!dryDone.has(sig)) { writeMp3(dry, path.join(outDir, dryFile)); dryDone.add(sig); }
  writeMp3(wet, path.join(outDir, wetFile));
  out[slug] = { on, setting, dry: dryFile, wet: wetFile, seconds: LEN, matchDb: Math.round(db(match) * 10) / 10 };
  console.log(`${slug.padEnd(9)} ${on.padEnd(9)} level-match gain ${db(match).toFixed(1)} dB  crest dry ${(db(peak(dry)) - db(rms(dry))).toFixed(1)} wet ${(db(peak(wet)) - db(rms(wet))).toFixed(1)} dB`);
}
fs.writeFileSync(path.join(site, 'src', 'audio.json'), JSON.stringify(out, null, 2) + '\n');
fs.rmSync(tmp, { recursive: true, force: true });
console.log('wrote', Object.keys(out).length, 'demos;', fs.readdirSync(outDir).map((f) => `${f} ${(fs.statSync(path.join(outDir, f)).size / 1024).toFixed(0)}k`).join(', '));
