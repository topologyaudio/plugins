// node crates/ij-render/tools/null.js [--ij <IronjawClassics dir>] [--jobs N] [--models g-bus,p-eq-1a,...] [--all]
// Null test of the Rust port against the C++ models: every case of every scoreboard config (same knob and voicing
// assembly as IronjawClassics tools/fit.js + scoreboard.sh) is rendered with build/ijrender.exe and with
// target/release/ij-render.exe; prints peak and RMS residual (dBFS) per case (--all, else only cases above
// -90 dBFS) and the worst case per model.
const fs = require('fs'), path = require('path'), os = require('os'), { spawn } = require('child_process');
const arg = (k, d) => { const i = process.argv.indexOf('--' + k); return i > 0 ? process.argv[i + 1] : d; };
const ws = path.join(__dirname, '../../..');
const ij = path.resolve(arg('ij', path.join(ws, '../IronjawClassics')));
const cppExe = path.join(ij, process.env.IJ_BUILD || 'build', 'ijrender.exe');
const rsExe = path.join(ws, 'target/release/ij-render.exe');
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ijnull-'));
const jobs = +arg('jobs', Math.max(1, os.cpus().length - 1));
const showAll = process.argv.includes('--all');
const THRESH = -90;

// Which test configs belong to each plugin: test/scoreboard-map.json in the reference folder (plugin slug ->
// main config, voicing tag, extra configs), the same grouping the scoreboard uses.
const BOARD = Object.fromEntries(Object.entries(JSON.parse(fs.readFileSync(path.join(ij, 'test/scoreboard-map.json'), 'utf8'))).map(([slug, v]) => [slug, [v.cfg, v.tag, v.also]]));
const models = (arg('models') || Object.keys(BOARD).join(',')).split(',');
const readCfg = (n) => JSON.parse(fs.readFileSync(path.join(ij, 'test/configs', n + '.json'), 'utf8'));

function casesFor(m) {
  const [name, tagArg, also] = BOARD[m];
  const cfg = readCfg(name), fitc = cfg.fit || {}, tag = tagArg || name;
  const sigs = fitc.signals || fs.readdirSync(path.join(ij, 'test/signals')).map((f) => f.replace('.wav', ''));
  const voicing = fs.existsSync(path.join(ij, 'test/fits', tag + '.txt')) ? 'test/fits/' + tag + '.txt' : null;
  const groups = [[name, cfg, Object.keys(cfg.settings), sigs], ...also.map((n) => { const c = readCfg(n); return [n, c, Object.keys(c.settings), c.signals || sigs]; })];
  const out = [];
  for (const [gname, gcfg, gsets, gsigs] of groups) for (const s of gsets) {
    const st = gcfg.settings[s];
    for (const sig of (st.signals || gsigs)) {
      if (!fs.existsSync(path.join(ij, 'test/ref', gname, s, sig + '.wav'))) continue;
      const knobs = Object.entries({ ...gcfg.candBase, ...st.cand }).map(([k, v]) => `${k}=${v}`);
      out.push({ m, model: cfg.model, id: `${gname}/${s}/${sig}`, sig: `test/signals/${sig}.wav`, knobs, voicing });
    }
  }
  return out;
}

function readWav(file) {   // float32 stereo as written by both renderers
  const b = fs.readFileSync(file);
  let pos = 12;
  while (pos + 8 <= b.length) {
    const id = b.toString('ascii', pos, pos + 4), sz = b.readUInt32LE(pos + 4);
    if (id === 'data') return new Float32Array(b.buffer.slice(b.byteOffset + pos + 8, b.byteOffset + pos + 8 + sz));
    pos += 8 + sz + (sz & 1);
  }
  throw new Error('no data in ' + file);
}
const run = (exe, args) => new Promise((res, rej) => {
  const p = spawn(exe, args, { cwd: ij, stdio: ['ignore', 'ignore', 'pipe'] });
  let err = ''; p.stderr.on('data', (d) => (err += d));
  p.on('close', (code) => (code === 0 ? res() : rej(new Error(`${path.basename(exe)} ${args.join(' ')} -> ${code} ${err}`))));
});
const db = (x) => (x > 0 ? 20 * Math.log10(x) : -Infinity);

async function nullCase(c, i) {
  const a = path.join(tmp, `c${i}.wav`), b = path.join(tmp, `r${i}.wav`);
  const extra = [...(c.voicing ? ['@' + c.voicing] : []), ...c.knobs];   // voicing first, then knobs (fit.cpp order)
  await Promise.all([run(cppExe, [c.model, c.sig, a, ...extra]), run(rsExe, [c.model, c.sig, b, ...extra])]);
  const x = readWav(a), y = readWav(b);
  fs.unlinkSync(a); fs.unlinkSync(b);
  if (x.length !== y.length) return { ...c, peak: Infinity, rms: Infinity, note: `length ${x.length} vs ${y.length}` };
  let pk = 0, ss = 0, at = 0;
  for (let k = 0; k < x.length; ++k) { const d = Math.abs(x[k] - y[k]); ss += d * d; if (d > pk) { pk = d; at = k >> 1; } }
  return { ...c, peak: db(pk), rms: db(Math.sqrt(ss / x.length)), at };
}

(async () => {
  for (const exe of [cppExe, rsExe]) if (!fs.existsSync(exe)) { console.error('missing ' + exe); process.exit(1); }
  const all = models.flatMap(casesFor);
  console.log(`${all.length} cases, ${jobs} jobs\n  C++  ${cppExe}\n  Rust ${rsExe}\n`);
  const res = new Array(all.length);
  let next = 0, done = 0;
  await Promise.all(Array.from({ length: jobs }, async () => {
    for (let i; (i = next++) < all.length;) {
      try { res[i] = await nullCase(all[i], i); } catch (e) { res[i] = { ...all[i], peak: Infinity, rms: Infinity, note: e.message.slice(0, 200) }; }
      if (++done % 50 === 0) process.stderr.write(`  ${done}/${all.length}\n`);
    }
  }));
  const f = (v) => (v === -Infinity ? '  -inf' : v.toFixed(1).padStart(6));
  console.log('model   peak dBFS  rms dBFS  case (sample of peak)');
  for (const r of res) if (showAll || !(r.peak < THRESH)) console.log(`${r.m.padEnd(7)} ${f(r.peak)}    ${f(r.rms)}   ${r.id} ${r.knobs.join(' ')} ${r.note || `@${r.at}`}`);
  console.log('\nworst case per model (peak / rms residual, dBFS):');
  for (const m of models) {
    const rs = res.filter((r) => r.m === m);
    const w = rs.reduce((a, b) => (b.peak > a.peak ? b : a));
    const wr = rs.reduce((a, b) => (b.rms > a.rms ? b : a));
    const over = rs.filter((r) => !(r.peak < THRESH)).length;
    console.log(`  ${m.padEnd(7)} cases ${String(rs.length).padStart(3)} | worst peak ${f(w.peak)} (${w.id}) | worst rms ${f(wr.rms)} | above ${THRESH}: ${over}`);
  }
  fs.rmSync(tmp, { recursive: true, force: true });
})();
