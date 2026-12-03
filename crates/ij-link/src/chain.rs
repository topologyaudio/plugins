//! Same-channel matcher: works out ordered chains of plugins from block fingerprints ([`crate::fp`]).
//!
//! Plugin A feeds plugin B when A's output chunk hashes equal B's input chunk hashes over a run of
//! chunks that are not silent (each chunk hash covers its length too). The matcher keeps a window of recent fingerprints (8 s by default), counts hits
//! per pair, and decides links:
//!
//! - evidence for A = A's recent output chunks that were not silent;
//!   confidence(A to B) = hits(A to B) / evidence(A), capped at 1;
//! - a link needs at least `min_run` hits and `min_confidence`;
//! - silence never links (silent blocks are not evidence and never hit), and while a node has too
//!   little fresh evidence (its audio is silent, or it stopped) its last links are kept ("held");
//! - when B passes its input through untouched, A matches both B and C: the shortcut A to C is
//!   dropped because A to B and B to C explain it (transitive reduction);
//! - each node has at most one successor and one predecessor; ties go to the link that already
//!   existed, so the answer stays stable when two channels carry identical audio.
//!
//! Limits (see docs/link.md): a plugin from another maker between two IronJaw plugins changes the
//! audio, so the chain splits into two pieces there; two channels carrying bit-identical audio
//! through identical settings cannot be told apart.
use crate::fp::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

#[derive(Clone, Debug, PartialEq)]
pub struct MatchParams {
    /// how long fingerprints count, ms
    pub window_ms: u64,
    /// consecutive matched chunks needed for a link
    pub min_run: usize,
    /// hits / evidence needed for a link
    pub min_confidence: f32,
    /// evidence a node needs before its links are re-decided (below this they are held)
    pub min_evidence: usize,
    /// an output chunk of A and the matching input chunk of B must reach the matcher within this
    /// many ms of each other (reporting delay); the same audio played later never matches
    pub tolerance_ms: u64,
    /// index entries kept per hash (the newest win)
    pub per_hash: usize,
    /// chunks accepted per node per second (the rest are dropped)
    pub max_rate: u32,
}
impl Default for MatchParams {
    fn default() -> Self {
        Self { window_ms: 8000, min_run: 6, min_confidence: 0.6, min_evidence: 6, tolerance_ms: 300, per_hash: 8, max_rate: 2000 }
    }
}

/// One link in a chain.
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub from: String,
    pub to: String,
    pub confidence: f32,
    /// kept from earlier evidence because the audio is silent now
    pub held: bool,
}

/// Plugins on one channel, in signal order.
#[derive(Clone, Debug, PartialEq)]
pub struct Chain {
    pub nodes: Vec<String>,
    /// the weakest link's confidence (1 for a single node)
    pub confidence: f32,
    pub links: Vec<Link>,
}

#[derive(Default)]
struct Node {
    id: String,
    present: bool,
    local: bool,
    /// times of output chunks that count as evidence
    evidence: VecDeque<u64>,
    tokens: f64,
    last_feed: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Decided {
    to: usize,
    confidence: f32,
    held: bool,
}

/// Most hits remembered per pair.
const MAX_HITS: usize = 4096;

/// Fingerprint matcher. Not thread-safe by itself; the hub keeps it behind its own lock (not the
/// one that guards the instance list) and never calls user code while holding it. Every `feed`
/// does a bounded amount of work: at most `per_hash` index entries are looked at.
pub struct Matcher {
    p: MatchParams,
    nodes: Vec<Node>,
    free: Vec<usize>,
    by_id: HashMap<String, usize>,
    /// hash -> (node, time, chunk number), newest last, at most `per_hash`
    out_index: HashMap<u64, Vec<(usize, u64, u64)>>,
    in_index: HashMap<u64, Vec<(usize, u64, u64)>>,
    /// (time, node, input key, output key) for expiry
    log: VecDeque<(u64, usize, Option<u64>, Option<u64>)>,
    /// (from, to) -> (time, chunk number of `from`'s output)
    hits: HashMap<(usize, usize), VecDeque<(u64, u64)>>,
    links: BTreeMap<usize, Decided>,
}

impl Default for Matcher {
    fn default() -> Self {
        Self::new(MatchParams::default())
    }
}

impl Matcher {
    pub fn new(p: MatchParams) -> Matcher {
        Matcher {
            p,
            nodes: Vec::new(),
            free: Vec::new(),
            by_id: HashMap::new(),
            out_index: HashMap::new(),
            in_index: HashMap::new(),
            log: VecDeque::new(),
            hits: HashMap::new(),
            links: BTreeMap::new(),
        }
    }

    /// Add a participant (an instance, or a local node such as a Cohort strip).
    pub fn add_node(&mut self, id: &str, local: bool) {
        if let Some(&i) = self.by_id.get(id) {
            self.nodes[i].present = true;
            self.nodes[i].local = local;
            return;
        }
        let node = Node { id: id.to_string(), present: true, local, tokens: self.p.max_rate as f64, ..Default::default() };
        let i = match self.free.pop() {
            Some(i) => {
                self.nodes[i] = node;
                i
            }
            None => {
                self.nodes.push(node);
                self.nodes.len() - 1
            }
        };
        self.by_id.insert(id.to_string(), i);
    }

    /// Remove a participant and everything that involves it; its slot is reused.
    pub fn remove_node(&mut self, id: &str) {
        let Some(i) = self.by_id.remove(id) else { return };
        self.nodes[i] = Node::default();
        self.links.retain(|from, d| *from != i && d.to != i);
        self.hits.retain(|(a, b), _| *a != i && *b != i);
        for index in [&mut self.in_index, &mut self.out_index] {
            index.retain(|_, v| {
                v.retain(|e| e.0 != i);
                !v.is_empty()
            });
        }
        self.log.retain(|e| e.1 != i);
        self.free.push(i);
    }

    pub fn has_node(&self, id: &str) -> bool {
        self.by_id.contains_key(id)
    }

    /// Index entries, hits and log entries held (for tests and diagnostics).
    pub fn size(&self) -> usize {
        self.out_index.values().map(Vec::len).sum::<usize>()
            + self.in_index.values().map(Vec::len).sum::<usize>()
            + self.hits.values().map(VecDeque::len).sum::<usize>()
            + self.log.len()
            + self.nodes.len()
    }

    fn insert(index: &mut HashMap<u64, Vec<(usize, u64, u64)>>, k: u64, e: (usize, u64, u64), cap: usize) {
        let v = index.entry(k).or_default();
        if v.len() >= cap {
            v.remove(0);
        }
        v.push(e);
    }

    fn hit(&mut self, from: usize, to: usize, now: u64, seq: u64) {
        let h = self.hits.entry((from, to)).or_default();
        if h.len() >= MAX_HITS {
            h.pop_front();
        }
        h.push_back((now, seq));
    }

    /// Feed one chunk of node `id`, received at `now` ms. Unknown ids, chunks that are not
    /// evidence, and chunks over the node's rate are ignored.
    pub fn feed(&mut self, id: &str, e: Entry, now: u64) {
        let Some(&a) = self.by_id.get(id) else { return };
        let rate = self.p.max_rate as f64;
        let n = &mut self.nodes[a];
        n.tokens = (n.tokens + now.saturating_sub(n.last_feed) as f64 * rate / 1000.0).min(rate);
        n.last_feed = now;
        if n.tokens < 1.0 {
            return;
        }
        n.tokens -= 1.0;
        if !e.is_loud() {
            return;
        }
        let tol = self.p.tolerance_ms;
        let cap = self.p.per_hash;
        let k = e.hash;
        if e.is_output() {
            let n = &mut self.nodes[a];
            n.evidence.push_back(now);
            if n.evidence.len() > MAX_HITS {
                n.evidence.pop_front();
            }
            let found: Vec<usize> = self
                .in_index
                .get(&k)
                .map(|v| v.iter().filter(|&&(b, t, _)| b != a && self.nodes[b].present && now.abs_diff(t) <= tol).map(|x| x.0).collect())
                .unwrap_or_default();
            for b in found {
                self.hit(a, b, now, e.seq);
            }
            Self::insert(&mut self.out_index, k, (a, now, e.seq), cap);
            self.log.push_back((now, a, None, Some(k)));
        } else {
            let found: Vec<(usize, u64)> = self
                .out_index
                .get(&k)
                .map(|v| v.iter().filter(|&&(c, t, _)| c != a && self.nodes[c].present && now.abs_diff(t) <= tol).map(|x| (x.0, x.2)).collect())
                .unwrap_or_default();
            for (c, seq) in found {
                self.hit(c, a, now, seq);
            }
            Self::insert(&mut self.in_index, k, (a, now, e.seq), cap);
            self.log.push_back((now, a, Some(k), None));
        }
    }

    fn expire(&mut self, now: u64) {
        let cutoff = now.saturating_sub(self.p.window_ms);
        while let Some(&(t, n, ik, ok)) = self.log.front() {
            if t >= cutoff {
                break;
            }
            self.log.pop_front();
            for (key, index) in [(ik, &mut self.in_index), (ok, &mut self.out_index)] {
                if let Some(k) = key {
                    if let Some(v) = index.get_mut(&k) {
                        // at most `per_hash` entries
                        v.retain(|&(m, tt, _)| !(m == n && tt <= t));
                        if v.is_empty() {
                            index.remove(&k);
                        }
                    }
                }
            }
        }
        for n in &mut self.nodes {
            while n.evidence.front().is_some_and(|&t| t < cutoff) {
                n.evidence.pop_front();
            }
        }
        self.hits.retain(|_, v| {
            while v.front().is_some_and(|&(t, _)| t < cutoff) {
                v.pop_front();
            }
            !v.is_empty()
        });
    }

    /// Distinct matched chunks and the longest run of consecutive ones.
    fn run_of(hits: &VecDeque<(u64, u64)>) -> (usize, usize) {
        let mut seqs: Vec<u64> = hits.iter().map(|h| h.1).collect();
        seqs.sort_unstable();
        seqs.dedup();
        let (mut best, mut cur) = (0usize, 0usize);
        for (i, s) in seqs.iter().enumerate() {
            cur = if i > 0 && *s == seqs[i - 1] + 1 { cur + 1 } else { 1 };
            best = best.max(cur);
        }
        (seqs.len(), best)
    }

    /// Re-decide links from the current window. Returns true when the chains changed.
    pub fn update(&mut self, now: u64) -> bool {
        self.expire(now);
        let before: BTreeSet<(usize, usize)> = self.links.iter().map(|(a, d)| (*a, d.to)).collect();

        // candidates per node with enough evidence; nodes without keep their links (held)
        let mut cands: BTreeMap<usize, Vec<(usize, f32, usize)>> = BTreeMap::new();
        let mut held: BTreeMap<usize, Decided> = BTreeMap::new();
        for (a, n) in self.nodes.iter().enumerate() {
            if !n.present {
                continue;
            }
            let ev = n.evidence.len();
            if ev < self.p.min_evidence {
                if let Some(d) = self.links.get(&a) {
                    held.insert(a, Decided { held: true, ..*d });
                }
                continue;
            }
            let mut c: Vec<(usize, f32, usize)> = self
                .hits
                .iter()
                .filter(|((x, b), _)| *x == a && self.nodes[*b].present)
                .filter_map(|((_, b), v)| {
                    let (distinct, run) = Self::run_of(v);
                    let conf = (distinct as f32 / ev as f32).min(1.0);
                    (run >= self.p.min_run && conf >= self.p.min_confidence).then_some((*b, conf, distinct))
                })
                .collect();
            c.sort_by(|x, y| y.1.total_cmp(&x.1).then(y.2.cmp(&x.2)).then(x.0.cmp(&y.0)));
            cands.insert(a, c);
        }

        // transitive reduction: A to C is a shortcut when A to B and B to C are both explained
        let succ_of = |b: usize, cands: &BTreeMap<usize, Vec<(usize, f32, usize)>>, held: &BTreeMap<usize, Decided>| -> Vec<usize> {
            match (cands.get(&b), held.get(&b)) {
                (Some(v), _) => v.iter().map(|x| x.0).collect(),
                (None, Some(d)) => vec![d.to],
                _ => Vec::new(),
            }
        };
        let mut edges: Vec<(usize, usize, f32, usize)> = Vec::new();
        for (&a, c) in &cands {
            for &(to, conf, h) in c {
                let shortcut = c.iter().any(|&(mid, _, _)| mid != to && succ_of(mid, &cands, &held).contains(&to));
                if !shortcut {
                    edges.push((a, to, conf, h));
                }
            }
        }

        // greedy assignment: one successor and one predecessor per node; ties keep existing links
        let existing = &self.links;
        edges.sort_by(|x, y| {
            y.2.total_cmp(&x.2)
                .then(y.3.cmp(&x.3))
                .then_with(|| {
                    let kx = existing.get(&x.0).is_some_and(|d| d.to == x.1);
                    let ky = existing.get(&y.0).is_some_and(|d| d.to == y.1);
                    ky.cmp(&kx)
                })
                .then(x.0.cmp(&y.0))
                .then(x.1.cmp(&y.1))
        });
        let mut next: BTreeMap<usize, Decided> = BTreeMap::new();
        let mut has_pred: BTreeSet<usize> = BTreeSet::new();
        for (a, d) in &held {
            next.insert(*a, *d);
            has_pred.insert(d.to);
        }
        for (a, b, conf, _) in edges {
            if next.contains_key(&a) || has_pred.contains(&b) || self.would_cycle(&next, a, b) {
                continue;
            }
            next.insert(a, Decided { to: b, confidence: conf, held: false });
            has_pred.insert(b);
        }
        self.links = next;
        let after: BTreeSet<(usize, usize)> = self.links.iter().map(|(a, d)| (*a, d.to)).collect();
        before != after
    }

    fn would_cycle(&self, links: &BTreeMap<usize, Decided>, a: usize, b: usize) -> bool {
        let mut cur = b;
        for _ in 0..=self.nodes.len() {
            if cur == a {
                return true;
            }
            match links.get(&cur) {
                Some(d) => cur = d.to,
                None => return false,
            }
        }
        true
    }

    /// Every present node in exactly one chain, chains sorted by their first node's id.
    pub fn chains(&self) -> Vec<Chain> {
        let mut has_pred = BTreeSet::new();
        for d in self.links.values() {
            has_pred.insert(d.to);
        }
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        let heads: Vec<usize> = (0..self.nodes.len()).filter(|i| self.nodes[*i].present && !has_pred.contains(i)).collect();
        for h in heads {
            let mut nodes = vec![self.nodes[h].id.clone()];
            let mut links = Vec::new();
            seen.insert(h);
            let mut cur = h;
            while let Some(d) = self.links.get(&cur) {
                if !seen.insert(d.to) {
                    break;
                }
                links.push(Link { from: self.nodes[cur].id.clone(), to: self.nodes[d.to].id.clone(), confidence: d.confidence, held: d.held });
                nodes.push(self.nodes[d.to].id.clone());
                cur = d.to;
            }
            let confidence = links.iter().map(|l| l.confidence).fold(1.0f32, f32::min);
            out.push(Chain { nodes, confidence, links });
        }
        out.sort_by(|a, b| a.nodes[0].cmp(&b.nodes[0]));
        out
    }

    /// (chain index, position) of a node in [`Matcher::chains`] order.
    pub fn placement(&self, id: &str) -> Option<(usize, usize)> {
        self.chains().iter().enumerate().find_map(|(c, ch)| ch.nodes.iter().position(|n| n == id).map(|p| (c, p)))
    }

    /// Ids of the local participants.
    pub fn local_nodes(&self) -> Vec<String> {
        self.nodes.iter().filter(|n| n.present && n.local).map(|n| n.id.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fp::{LOUD as L, OUTPUT};

    /// One block of a node: its input chunk and its output chunk (tests treat a block as one chunk).
    fn blk(m: &mut Matcher, id: &str, input: u64, output: u64, flags: u8, t: u64) {
        let loud = if flags != 0 { L } else { 0 };
        // blocks are 10 ms apart in these tests, so t / 10 numbers them consecutively
        m.feed(id, Entry { seq: t / 10, hash: input, len: 1024, flags: loud }, t);
        m.feed(id, Entry { seq: t / 10, hash: output, len: 1024, flags: loud | OUTPUT }, t);
    }

    /// Deterministic stand-in for "hash of a block".
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }
    }

    const LOUD: u8 = 3;

    /// One channel: `ids` in order, each changing the audio, fed `blocks` blocks from `t0` (10 ms apart).
    /// Returns the last output hash source state so callers can continue.
    fn run_chain(m: &mut Matcher, rng: &mut Rng, ids: &[&str], blocks: usize, t0: u64, flags: u8) -> u64 {
        let mut t = t0;
        for _ in 0..blocks {
            let mut x = rng.next();
            for id in ids {
                let y = rng.next();
                blk(m, id, x, y, flags, t);
                x = y;
            }
            t += 10;
        }
        t
    }

    fn ids_of(chains: &[Chain]) -> Vec<Vec<String>> {
        chains.iter().map(|c| c.nodes.clone()).collect()
    }

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn one_track_a_to_b_to_c() {
        let mut m = Matcher::default();
        for id in ["c", "a", "b"] {
            m.add_node(id, false);
        }
        let t = run_chain(&mut m, &mut Rng(1), &["a", "b", "c"], 400, 0, LOUD);
        assert!(m.update(t));
        let ch = m.chains();
        assert_eq!(ids_of(&ch), vec![v(&["a", "b", "c"])]);
        assert!(ch[0].confidence > 0.9, "{ch:?}");
        assert_eq!(m.placement("b"), Some((0, 1)));
        assert!(!m.update(t), "no change on a second look");
    }

    #[test]
    fn two_tracks_in_parallel() {
        let mut m = Matcher::default();
        for id in ["a1", "b1", "a2", "b2", "cohort1", "cohort2"] {
            m.add_node(id, id.starts_with("cohort"));
        }
        let mut r = Rng(7);
        let mut t = 0;
        for _ in 0..400 {
            t = run_chain(&mut m, &mut r, &["a1", "b1", "cohort1"], 1, t, LOUD);
            t = run_chain(&mut m, &mut r, &["a2", "b2", "cohort2"], 1, t - 10, LOUD);
        }
        m.update(t);
        assert_eq!(ids_of(&m.chains()), vec![v(&["a1", "b1", "cohort1"]), v(&["a2", "b2", "cohort2"])]);
        assert_eq!(m.placement("cohort2"), Some((1, 2)));
        assert_eq!(m.local_nodes(), v(&["cohort1", "cohort2"]));
    }

    #[test]
    fn identical_silence_never_links_and_silence_keeps_the_last_chain() {
        // silence on both tracks: every block hashes the same everywhere, flags say silent
        let mut m = Matcher::default();
        for id in ["a1", "b1", "a2", "b2"] {
            m.add_node(id, false);
        }
        let silent = 0x1234_5678_0000_0000u64; // chosen by the sampling mask, so only the flag protects
        let mut t = 0;
        for _ in 0..500 {
            for id in ["a1", "b1", "a2", "b2"] {
                blk(&mut m, id, silent, silent, 0, t);
            }
            t += 10;
        }
        m.update(t);
        assert_eq!(m.chains().len(), 4, "silence linked something: {:?}", m.chains());

        // audio establishes both chains ...
        let mut r = Rng(3);
        for _ in 0..400 {
            t = run_chain(&mut m, &mut r, &["a1", "b1"], 1, t, LOUD);
            t = run_chain(&mut m, &mut r, &["a2", "b2"], 1, t - 10, LOUD);
        }
        m.update(t);
        assert_eq!(ids_of(&m.chains()), vec![v(&["a1", "b1"]), v(&["a2", "b2"])]);
        // ... then 20 s of identical silence: the chains are held, not dropped or crossed
        for _ in 0..2000 {
            for id in ["a1", "b1", "a2", "b2"] {
                blk(&mut m, id, silent, silent, 0, t);
            }
            t += 10;
            if t % 1000 == 0 {
                m.update(t);
            }
        }
        m.update(t);
        let ch = m.chains();
        assert_eq!(ids_of(&ch), vec![v(&["a1", "b1"]), v(&["a2", "b2"])]);
        assert!(ch.iter().all(|c| c.links.iter().all(|l| l.held)));
    }

    #[test]
    fn a_silent_gap_in_the_middle_keeps_the_chain() {
        let mut m = Matcher::default();
        for id in ["a", "b", "c"] {
            m.add_node(id, false);
        }
        let mut r = Rng(11);
        let mut t = run_chain(&mut m, &mut r, &["a", "b", "c"], 300, 0, LOUD);
        m.update(t);
        // 12 s pause (longer than the window), then audio again
        t = run_chain(&mut m, &mut r, &["a", "b", "c"], 1200, t, 0);
        m.update(t);
        assert_eq!(ids_of(&m.chains()), vec![v(&["a", "b", "c"])]);
        t = run_chain(&mut m, &mut r, &["a", "b", "c"], 300, t, LOUD);
        m.update(t);
        let ch = m.chains();
        assert_eq!(ids_of(&ch), vec![v(&["a", "b", "c"])]);
        assert!(ch[0].links.iter().all(|l| !l.held));
    }

    #[test]
    fn a_foreign_plugin_in_the_middle_splits_the_chain() {
        let mut m = Matcher::default();
        for id in ["a", "b", "c"] {
            m.add_node(id, false);
        }
        let mut r = Rng(5);
        let mut t = 0;
        for _ in 0..400 {
            let x = r.next();
            let ya = r.next();
            blk(&mut m, "a", x, ya, LOUD, t);
            let yb = r.next();
            blk(&mut m, "b", ya, yb, LOUD, t);
            // another maker's plugin changes the audio between b and c
            let foreign = r.next();
            blk(&mut m, "c", foreign, r.next(), LOUD, t);
            t += 10;
        }
        m.update(t);
        assert_eq!(ids_of(&m.chains()), vec![v(&["a", "b"]), v(&["c"])]);
    }

    #[test]
    fn a_transparent_plugin_does_not_create_a_shortcut() {
        // b passes audio untouched (out == in): a matches both b and c; the chain stays a, b, c
        let mut m = Matcher::default();
        for id in ["a", "b", "c"] {
            m.add_node(id, false);
        }
        let mut r = Rng(9);
        let mut t = 0;
        for _ in 0..400 {
            let x = r.next();
            let y = r.next();
            blk(&mut m, "a", x, y, LOUD, t);
            blk(&mut m, "b", y, y, LOUD, t);
            blk(&mut m, "c", y, r.next(), LOUD, t);
            t += 10;
        }
        m.update(t);
        assert_eq!(ids_of(&m.chains()), vec![v(&["a", "b", "c"])]);
    }

    #[test]
    fn duplicated_tracks_with_identical_audio_stay_paired_and_stable() {
        // a duplicated track: same audio, same settings, so a1/a2 outputs equal b1/b2 inputs
        let mut m = Matcher::default();
        for id in ["a1", "b1", "a2", "b2"] {
            m.add_node(id, false);
        }
        let mut r = Rng(13);
        let mut t = 0;
        for round in 0..3 {
            for _ in 0..400 {
                let (x, y, z) = (r.next(), r.next(), r.next());
                for (a, b) in [("a1", "b1"), ("a2", "b2")] {
                    blk(&mut m, a, x, y, LOUD, t);
                    blk(&mut m, b, y, z, LOUD, t);
                }
                t += 10;
            }
            m.update(t);
            let ch = m.chains();
            assert_eq!(ch.len(), 2, "round {round}: {ch:?}");
            assert!(ch.iter().all(|c| c.nodes.len() == 2));
            if round == 0 {
                assert_eq!(ids_of(&ch), vec![v(&["a1", "b1"]), v(&["a2", "b2"])]);
            } else {
                assert_eq!(ids_of(&ch), vec![v(&["a1", "b1"]), v(&["a2", "b2"])], "the pairing changed");
            }
        }
    }

    #[test]
    fn removing_a_node_drops_its_links() {
        let mut m = Matcher::default();
        for id in ["a", "b", "c"] {
            m.add_node(id, false);
        }
        let t = run_chain(&mut m, &mut Rng(2), &["a", "b", "c"], 400, 0, LOUD);
        m.update(t);
        m.remove_node("b");
        assert_eq!(ids_of(&m.chains()), vec![v(&["a"]), v(&["c"])]);
        assert!(!m.has_node("b"));
    }

    use crate::fp::Chunker;

    /// Real audio through real chunkers: node `id` receives `input` and passes on `output`
    /// (stereo, same in both channels), reported as if it played from `t0` ms at 48 kHz.
    struct Stream {
        cin: Chunker,
        cout: Chunker,
        sin: u64,
        sout: u64,
    }
    impl Stream {
        fn new() -> Stream {
            Stream { cin: Chunker::default(), cout: Chunker::default(), sin: 0, sout: 0 }
        }
        fn play(&mut self, m: &mut Matcher, id: &str, input: &[f32], output: &[f32], t0: u64) {
            for k in (0..input.len()).step_by(480) {
                let e = (k + 480).min(input.len());
                let t = t0 + (e as u64 * 1000) / 48_000;
                let mut got = Vec::new();
                self.cin.push(&[&input[k..e], &input[k..e]], |c| got.push((c, 0)));
                self.cout.push(&[&output[k..e], &output[k..e]], |c| got.push((c, OUTPUT)));
                for (c, s) in got {
                    let seq = if s == 0 { &mut self.sin } else { &mut self.sout };
                    m.feed(id, Entry { seq: *seq, hash: c.hash, len: c.len, flags: s | if c.evidence { L } else { 0 } }, t);
                    *seq += 1;
                }
            }
        }
    }

    fn noise(n: usize, seed: u32) -> Vec<f32> {
        crate::fp::tests::signal(n, seed)[0].clone()
    }

    fn two_tracks(m: &mut Matcher, x1: &[f32], x2: &[f32], offset2: u64) {
        for id in ["a1", "b1", "a2", "b2"] {
            m.add_node(id, false);
        }
        let g = |x: &[f32], k: f32| -> Vec<f32> { x.iter().map(|v| v * k).collect() };
        let (y1, z1, y2, z2) = (g(x1, 0.5), g(x1, 0.25), g(x2, 0.5), g(x2, 0.25));
        Stream::new().play(m, "a1", x1, &y1, 0);
        Stream::new().play(m, "b1", &y1, &z1, 0);
        Stream::new().play(m, "a2", x2, &y2, offset2);
        Stream::new().play(m, "b2", &y2, &z2, offset2);
    }

    #[test]
    fn dc_on_two_tracks_links_nothing() {
        // the same constant on both tracks hashes the same everywhere; it is never evidence
        let mut m = Matcher::default();
        let dc = vec![0.3f32; 48_000 * 4];
        two_tracks(&mut m, &dc, &dc, 0);
        m.update(4000);
        assert_eq!(m.chains().len(), 4, "{:?}", m.chains());
    }

    #[test]
    fn nan_on_two_tracks_links_nothing() {
        let mut m = Matcher::default();
        let mut x = noise(48_000 * 4, 21);
        for v in x.iter_mut().step_by(97) {
            *v = f32::NAN;
        }
        two_tracks(&mut m, &x, &x, 0);
        m.update(4000);
        assert_eq!(m.chains().len(), 4, "{:?}", m.chains());
    }

    #[test]
    fn the_same_loop_on_two_tracks() {
        // a one-second loop played four times
        let lp = noise(48_000, 33);
        let x: Vec<f32> = lp.iter().cycle().take(48_000 * 4).copied().collect();
        // (1) one track: repeated chunks do not confuse it; still a1 -> b1
        let mut m = Matcher::default();
        for id in ["a1", "b1"] {
            m.add_node(id, false);
        }
        let y: Vec<f32> = x.iter().map(|v| v * 0.5).collect();
        let z: Vec<f32> = x.iter().map(|v| v * 0.25).collect();
        Stream::new().play(&mut m, "a1", &x, &y, 0);
        Stream::new().play(&mut m, "b1", &y, &z, 0);
        m.update(4000);
        assert_eq!(ids_of(&m.chains()), vec![v(&["a1", "b1"])]);
        // (2) two tracks, the second playing it 2.5 s later: the same audio at another time never
        // matches (outside the reporting tolerance), so the tracks stay apart
        let mut m = Matcher::default();
        two_tracks(&mut m, &x, &x, 2_500);
        m.update(6500);
        assert_eq!(ids_of(&m.chains()), vec![v(&["a1", "b1"]), v(&["a2", "b2"])]);
        // (3) two tracks playing it at the same moment through the same settings: bit-identical
        // audio cannot be told apart; the matcher still gives two chains of two (pairing arbitrary
        // but stable), never one chain of four
        let mut m = Matcher::default();
        two_tracks(&mut m, &x, &x, 0);
        m.update(4000);
        let ch = m.chains();
        assert_eq!(ch.len(), 2, "{ch:?}");
        assert!(ch.iter().all(|c| c.nodes.len() == 2 && c.nodes[0].starts_with('a') && c.nodes[1].starts_with('b')));
    }

    #[test]
    fn a_flood_stays_bounded() {
        // one peer sends a million chunks with one hash, and a million different ones
        let mut m = Matcher::default();
        for id in ["a", "b", "c"] {
            m.add_node(id, false);
        }
        let t0 = std::time::Instant::now();
        for i in 0..1_000_000u64 {
            let t = i / 100; // 100 000 chunks a second, far over the rate
            m.feed("a", Entry { seq: i, hash: 42, len: 300, flags: L | OUTPUT }, t);
            m.feed("b", Entry { seq: i, hash: 42, len: 300, flags: L }, t);
            m.feed("c", Entry { seq: i, hash: i, len: 300, flags: L }, t);
            if i % 50_000 == 0 {
                m.update(t);
            }
        }
        m.update(10_000);
        let took = t0.elapsed();
        let size = m.size();
        // rate-capped: 3 nodes x 2000 chunks/s x 8 s window, plus bounded hits
        assert!(size < 3 * 2000 * 8 * 2 + 2 * MAX_HITS, "size {size}");
        assert!(took < std::time::Duration::from_secs(10), "took {took:?}");
        // node slots are reused
        for k in 0..1000 {
            let id = format!("n{k}");
            m.add_node(&id, false);
            m.remove_node(&id);
        }
        assert!(m.nodes.len() <= 4);
    }

    #[test]
    fn too_few_hits_do_not_link() {
        let mut m = Matcher::default();
        for id in ["a", "b"] {
            m.add_node(id, false);
        }
        // 4 chunks: under min_run
        let t = run_chain(&mut m, &mut Rng(4), &["a", "b"], 4, 0, LOUD);
        m.update(t);
        assert_eq!(m.chains().len(), 2);
    }
}
