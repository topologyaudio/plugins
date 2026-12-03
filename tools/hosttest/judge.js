// node judge.js <out-dir> - pass/fail of the linked-read host test from readings-p1.log and readings-p2.log.
// Align: every measurement +120 samples (+-1) and inverted, the last with confidence >= 0.5.
// Unmask: at least 3 readings with fight in the 2 kHz region (1.6-2.5 kHz), none with a fight at 250 Hz or 8 kHz.
// Meter: the linked instance reads the tone track at -23.0 LUFS (+-0.2): 5+ momentary readings and the integrated.
// Each phase is judged on its own; phase 2 has no pick hint, so a pass there means the link came back from the
// saved project.
const fs = require('fs'), path = require('path');
const dir = process.argv[2];
let allPass = true;
for (const phase of [1, 2]) {
  const f = path.join(dir, `readings-p${phase}.log`);
  if (!fs.existsSync(f)) { console.log(`phase ${phase}: no readings`); allPass = false; continue; }
  const lines = fs.readFileSync(f, 'utf8').split(/\r?\n/).filter(Boolean);
  const align = lines.filter((l) => / align .*lag_samples=/.test(l)).map((l) => ({
    lag: +l.match(/lag_samples=(-?[\d.]+)/)[1], inv: /inverted=true/.test(l), conf: +l.match(/confidence=([\d.]+)/)[1], ref: l.match(/ref="([^"]*)"/)[1] }));
  const unm = lines.filter((l) => / unmask .*overall=/.test(l)).map((l) => ({
    overall: +l.match(/overall=([\d.]+)/)[1], bands: [...l.matchAll(/(\d+)Hz:([\d.]+)/g)].map((m) => [+m[1], +m[2]]), ref: l.match(/ref="([^"]*)"/)[1] }))
    .filter((u) => u.overall > 0.05);
  const met = lines.filter((l) => / meter mode=linked/.test(l)).map((l) => ({
    m: +l.match(/momentary=(-?[\d.]+|-inf)/)[1], i: +l.match(/integrated=(-?[\d.]+|-inf)/)[1], src: l.match(/source="([^"]*)"/)[1] }))
    .filter((x) => Number.isFinite(x.m) && Number.isFinite(x.i));
  const a = align[align.length - 1], u = unm[unm.length - 1], m = met[met.length - 1];
  const wrong = align.filter((x) => Math.abs(x.lag - 120) > 1 || !x.inv).length;
  const aPass = !!a && wrong === 0 && Math.abs(a.lag - 120) <= 1 && a.inv && a.conf >= 0.5;
  const uGood = unm.filter((x) => x.bands.some(([hz]) => hz >= 1500 && hz <= 2600)).length;
  const uBad = unm.filter((x) => x.bands.some(([hz]) => hz < 400 || hz > 6500)).length;
  const uPass = uGood >= 3 && uBad === 0;
  const mGood = met.filter((x) => Math.abs(x.m + 23) <= 0.2).length;
  const mPass = !!m && mGood >= 5 && Math.abs(m.i + 23) <= 0.2;
  console.log(`phase ${phase} Align  ${aPass ? 'PASS' : 'FAIL'} ${a ? `lag ${a.lag} samples, inverted ${a.inv}, confidence ${a.conf}, reference "${a.ref}" (${align.length} readings, ${wrong} off by more than 1 sample)` : 'no measurement'}`);
  console.log(`phase ${phase} Unmask ${uPass ? 'PASS' : 'FAIL'} ${u ? `overall ${u.overall}, fight ${u.bands.map(([h, v]) => h + ' Hz ' + v).join(', ')}, reference "${u.ref}" (${uGood} readings with the 2 kHz fight, ${uBad} with a fight at 250 Hz or 8 kHz)` : 'no measurement'}`);
  console.log(`phase ${phase} Meter  ${mPass ? 'PASS' : 'FAIL'} ${m ? `linked: momentary ${m.m} LUFS, integrated ${m.i} LUFS, source "${m.src}" (${mGood} of ${met.length} momentary readings within 0.2 dB of -23.0)` : 'no linked reading'}`);
  allPass = allPass && aPass && uPass && mPass;
}
console.log(allPass ? 'ALL PASS' : 'NOT ALL PASS');
