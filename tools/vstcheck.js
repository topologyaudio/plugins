// node tools/vstcheck.js [signal] - loads each bundled Rust VST3 (target/bundled) in the JUCE offline host
// (IronjawClassics vstrender.exe), renders at default and at a non-default setting, renders the same case with
// ij-render (the Rust model without a plugin wrapper) and prints the null depth. Proves the wrapper's parameter
// mapping, init order and latency reporting match the scored model.
const fs = require('fs'), path = require('path'), os = require('os'), { execFileSync } = require('child_process');
const root = path.join(__dirname, '..');
const ijc = path.join(root, '..', 'IronjawClassics');
const wav = require(path.join(ijc, 'tools', 'wav'));
const host = path.join(ijc, 'build/vstrender_artefacts/Release/vstrender.exe');
const render = path.join(root, 'target/release/ij-render.exe');
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ijvst-'));
const sig = path.join(ijc, 'test/signals', (process.argv[2] || 'prog_mix') + '.wav');

// [bundle, model, cases: [label, plugin params (vstrender syntax), ij-render knobs]]
// continuous params are given as exact normalised values (text matching in the host lands on rounded values)
const P = [
  ["Topology G-Bus", "gbus", [["default", {}, []], ["thr-7.5 4:1 3ms 0.3s", { Threshold: 0.25, Ratio: "=4:1", Attack: "=3 ms", Release: "=0.3 s" }, ["thresh=-7.5", "ratio=4", "attack=3", "release=0.3"]]]],
  ["Topology P-EQ 1A", "peq1a", [["default", {}, []], ["lf+5 hf12k+2.5", { "LF Boost": 0.5, "HF Boost": 0.25, "High Freq (Hz)": "=12k" }, ["lfboost=5", "hfboost=2.5", "hf=12"]]]],
  ["Topology FET-76", "fet76", [["default", {}, []], ["8:1 atk4", { Ratio: "=8", Attack: 0.5 }, ["ratio=8", "attack=4"]]]],
  ["Topology Opto-2A", "opto2a", [["default", {}, []], ["pr50 limit", { "Peak Reduction": 0.5, Mode: "=Limit" }, ["pr=50", "limit=1"]]]],
  ["Topology 2500", "api2500", [["default", {}, []], ["thr-5 2:1 loud", { Threshold: 0.5, Ratio: "=2", Thrust: "=Loud" }, ["thresh=-5", "ratio=2", "thrust=2"]]]],
  ["Topology Tape 800", "tape800", [["default", {}, []], ["in+6 900", { Input: 0.5, Tape: "=900" }, ["input=6", "tape=900"]]]],
];

let worst = 0;
for (const [name, model, cases] of P) {
  const plug = path.join(root, 'target/bundled', name + '.vst3').split(path.sep).join('/');
  cases.forEach(([label, params, knobs], k) => {
    const vo = path.join(tmp, `vst_${model}_${k}.wav`), io = path.join(tmp, `ij_${model}_${k}.wav`), jf = path.join(tmp, `job_${model}_${k}.json`);
    fs.writeFileSync(jf, JSON.stringify({ plugin: plug, sr: 44100, block: 512, preroll: 1.0, jobs: [{ in: sig, out: vo, params }] }));
    let echo = '';
    try { echo = execFileSync(host, ['run', jf], { encoding: 'utf8' }).trim(); } catch (e) { console.log(name, label, 'HOST FAILED', String(e.message).slice(0, 300)); worst = 1e9; return; }
    execFileSync(render, [model, sig, io, ...knobs], { encoding: 'utf8' });
    const A = wav.read(vo), B = wav.read(io), n = Math.min(A.n, B.n);
    let e = 0, s = 0, pk = 0;
    for (let c = 0; c < 2; c++) for (let i = 0; i < n; i++) { const d = A.ch[c][i] - B.ch[c][i]; e += d * d; s += B.ch[c][i] ** 2; pk = Math.max(pk, Math.abs(d)); }
    const nl = -10 * Math.log10(e / (s || 1e-30) + 1e-30), pdb = pk > 0 ? 20 * Math.log10(pk) : -Infinity;
    const lat = (echo.match(/lat=(\d+)/) || [])[1];
    worst = Math.max(worst, pk);
    console.log(`${name.padEnd(12)} ${label.padEnd(22)} null ${nl.toFixed(1).padStart(6)} dB  peak diff ${pdb === -Infinity ? 'bit-exact' : pdb.toFixed(1) + ' dBFS'}  lat ${lat}`);
  });
}
console.log('worst peak difference', worst > 0 ? (20 * Math.log10(worst)).toFixed(1) + ' dBFS' : 'bit-exact');
fs.rmSync(tmp, { recursive: true, force: true });
