# ij-link: plugins and the hub

ij-link lets a hub (Topology Cohort 2, or the `ij-link-monitor` test program) see and talk to every Topology
plugin loaded in a DAW session:

1. which Topology plugins exist (a directory of instances, with changes as they happen);
2. which of them sit on the same channel as which Cohort strip, and in what order (chains);
3. their parameters, values and meters;
4. setting their parameters, routes and a few other things.

Everything stays on the computer. The plugins have no network code: no sockets of any kind, not even
loopback TCP. They talk to the hub over a local named pipe (`\\.\pipe\ironjaw-link-...`); the hub
refuses remote pipe clients, and the plugins refuse any pipe name outside the local pipe namespace.
ij-link carries control data only. Audio never goes over ij-link: that is ij-tap's job (one shared
memory segment, no hub). Block hashes for the chain matcher are control data.

Code: `crates/ij-link` (protocol, transport, discovery, fingerprints, matcher, client, hub, the
`ij-link-monitor` program) and `crates/ij-ui/src/link.rs` (the nih-plug side that `ij_device_plugin!`
wires into every plugin).

## Discovery

- A hub writes `hub-<pid>.json` into the discovery folder and removes it when it stops:

  ```json
  { "v": 1, "pid": 12345, "pipe": "\\\\.\\pipe\\ironjaw-link-12345-3f9a0c1d2e4b5a69",
    "app": "Topology Cohort", "version": "2.0.0", "started": 1764712345.25 }
  ```

- The folder is `%APPDATA%\IronJaw\link`. `IJ_LINK_DIR=<folder>` replaces it (tests, troubleshooting).
  `IJ_LINK=0` switches the plugin side off completely (no thread is started).
- A plugin that is not connected looks at the folder every 2.5 s. It ignores files over 4 KB, files of
  another protocol version, files whose process is gone, and any `pipe` that is not
  `\\.\pipe\ironjaw-link-<a-z 0-9 ->`. It never writes, deletes or follows anything else in them.
- Choosing a hub: a hub in the plugin's own process; else a hub in the nearest ancestor process (a
  sandboxed or bridged plugin host is a child of its DAW); else the only hub, when exactly one exists;
  otherwise none. With two unrelated DAWs running, a plugin in a third process stays unconnected rather
  than guess. A plugin binary is never connected to two hubs.
- After connecting, the plugin checks that the pipe belongs to the process that wrote the file. If the
  owner cannot be read, or is another process, the plugin disconnects (fail closed).
- The pipe's security descriptor allows only the current user and SYSTEM (a protected DACL with
  exactly those two grants), and the pipe rejects remote clients. A plugin host running as another
  user, or in a low-integrity sandbox or AppContainer, cannot connect (see "Unverified").
- The hub creates the pipe with `FILE_FLAG_FIRST_PIPE_INSTANCE` before it writes the file, so no other
  process can own that name. Hubs delete files left by crashed hubs when they start.

## Ownership of the hub

- One hub per process. `Hub::start` returns the hub already running in the process instead of
  opening a second pipe. Whoever embeds it keeps the `Arc<Hub>` (Cohort 2: created by its first strip,
  dropped with its last).
- When the last `Arc` is dropped (or `stop` is called) the hub closes every connection, joins its
  threads and removes its file. Plugins go back to scanning and connect to the next hub that appears
  ("that Cohort was removed, another one appears later").
- With no hub at all, plugins idle (below).

## Threads and the audio thread

Plugin side, per plugin binary (all instances of one plugin in one process share it):

- one background thread, started by the first instance's `initialize` and stopped by the last
  instance's drop. Its waits: 2.5 s between folder scans when there is no hub, at most one 50 ms tick
  when connected; both are cut short by the stop. Pipe writes give up after 200 ms.
- Stopping never blocks the host for long. The last `Link` drop takes the worker out of the runtime
  under its lock, releases the lock, sets the stop flag and wakes the thread, then waits at most
  150 ms (`client::JOIN_WAIT`) without holding any lock. Normally the thread has ended by then
  (tests: well under 200 ms, idle and connected) and is joined.
- A thread stuck in a file system call (a discovery folder on a stalled network share: `read_dir`, a
  file read and the process check have no timeout) is left to finish by itself. So that a late thread
  can never run code of an unloaded plugin binary, the module is pinned for as long as the thread may
  run: before starting the thread the plugin takes a module reference with `GetModuleHandleExW`
  (from an address inside the module). If the thread ends while it is still awaited, the waiting thread
  joins it and releases the reference with `FreeLibrary`. If it was given up on, the thread itself ends
  with `FreeLibraryAndExitThread`, which drops the reference and exits without returning into the
  module. A compare-and-swap on one state value decides which side releases. Remaining risk: a thread
  stuck forever keeps the plugin binary loaded (memory, not a crash) until the process exits; the given-up
  thread skips Rust's own thread clean-up (a few hundred bytes leaked). Tests stall the folder scan for
  1.5 s and check that the drop returns in under 300 ms and that the stuck thread ends by itself later.
- No hub: the thread wakes every 2.5 s, reads one small folder and sleeps. Nothing runs on the audio
  thread (fingerprints and link meters are skipped: one relaxed atomic load per block).
- Hub connected: one pipe connection carries every instance of the binary. Every 50 ms the thread sends
  the values that changed, the meters, routes that changed and the fingerprints; between ticks it waits
  on the pipe, so a hub message is handled as soon as it arrives.

Audio thread: no allocation, no locks, no I/O, no system calls. It touches only atomics, the override
table (atomics), a thread-local pointer (set and restored around `to_dsp`, no allocation) and the
fingerprinter, which writes to a fixed-size lock-free ring. nih-plug's `assert_process_allocs` stays on;
`crates/ij-ui` has a test that runs `.eff()` inside `assert_no_alloc`, and the debug standalone run
below exercised the linked audio path with the check active.

Hub side: one accept thread (it also runs the chain matcher five times a second) and two threads per
connected plugin binary (one reads, one writes, so a peer that is slow to read never stops the hub from
reading it; with one thread per side, both ends could block writing to each other). At most 64
connections, 512 instances per connection; a connection that has not said `hello` within 2 s is closed.
The chain matcher has its own lock, separate from the instance list, and every chunk it takes costs a
bounded amount of work, so `instances()`, `chains()` (a published copy) and `drain_events()` never wait
on matching (tests: under 1 ms during a flood of a million chunks). The embedder never gets a callback: it reads snapshots or drains a queue.

## Instance ids

An instance id is a u128 written as 32 lowercase hex characters, no dashes (`0123456789abcdef0011223344556677`),
the same form ij-tap uses for `InstanceId`. A plugin that uses both must announce the same id on both.

- A fresh id is made when an instance is created; it is saved with the project (field `ij-link` in
  the plugin state) and restored on load.
- The plugin can supply or change it (`Link::set_id`), for example after ij-tap handed it a fresh id
  because a live instance already uses the saved one. The client re-announces the instance with
  `prev` set; the hub renames the instance in place (same number, same values; event `IdChanged`).
- Duplicated tracks: when an instance takes an id that another instance of the same plugin in the same
  process already has, it gets a fresh one at once. Across processes (one plugin per sandbox process)
  the hub detects the clash and sends `clash` to the later one, which picks a fresh id. A plugin that
  mirrors the id elsewhere can watch `Link::id_generation()`.
- A re-rolled id is saved the next time the host saves the project. The host is not told the state
  changed, so if the person does not save, the copy gets a new id again on the next load.

## Setting parameters, per format

nih-plug lets a plugin change its own parameters only through the editor's `GuiContext`: the host is
told with begin/perform/end gestures (VST3 `IComponentHandler`, CLAP output events and
`request_flush`). That context exists only while the editor is open, and nih-plug's wrappers expect it
to be used on the GUI thread (VST3 hosts require component-handler calls there). There is no other
public way to change a parameter's value: the setters and the state loader are crate-private.
Tasks sent to the GUI thread with `execute_gui` reach `task_executor`, which gets no `GuiContext`.

So a hub `set` works through an override layer in the kit (`crates/ij-ui/src/link.rs`):

1. The value is clamped and snapped to what the parameter can hold, then written into the override
   table (atomics). The plugin's `to_dsp` reads parameters through `.eff()`, which returns the
   override while one is in effect and exactly `.value()` otherwise, so the DSP uses it from the next
   block (well under 50 ms), editor open or not. Knobs and selectors draw the value in effect.
2. Editor open: on the next frame (at most 33 ms later) every value the host has not heard about is
   sent as one gesture: begin for all, set for all, end for all. The host records it like a
   person's move (automation write, undo, generic UI).
3. Editor closed: the value stays in the override table, is saved with the project, and is sent to
   the host the moment the editor is next opened. The `set` reply says `"pending": true`, and the
   state lists the parameter under `pending`.
4. Last writer wins: an override ends as soon as the real parameter moves away from the value it had
   when the override was set. That happens when the host takes the gesture (VST3 sends it back in the
   next process call; CLAP applies the output event at the end of the cycle), and also when the person
   or host automation moves the parameter. Nothing re-asserts a hub value.
5. Project load: `Plugin::filter_state` turns saved overrides into the real parameter values of the
   loaded state, so the host reads them as the plugin's values. An enum saved by name (none of the
   seven plugins has one) cannot be written that way and stays an override.

Per format:

| | VST3 | CLAP | standalone |
| --- | --- | --- | --- |
| audio follows the `set` | next block | next block | next block |
| host told, editor open | `beginEdit`/`performEdit`/`endEdit` on the GUI thread | gesture output events, flushed by the host | n/a |
| host told, editor closed | when the editor next opens; on reload through the state | same | n/a |
| survives save and reload | yes (override saved, converted on load) | yes | n/a |

Limits:
- While the editor is closed the host's own idea of the value (its generic UI, an automation lane in
  read mode showing the old value) is stale until the editor opens or the project is reloaded.
- If host automation keeps sending exactly the value the parameter had before the `set` (a flat lane
  at that value), the override is not seen as overwritten and stays until the editor opens.
- A plugin's own `to_dsp` must read with `.eff()`. The seven kit plugins do. A plugin that does not
  still gets the value in its editor and in the host once the editor opens.

## Bypass

None of the seven plugins has a bypass parameter (nih-plug's host-side bypass is not a parameter they
declare), so `bypass` is absent for all of them. A plugin whose params include one with
`ParamFlags::BYPASS` reports its id in `bypass`, and the hub sets it like any other parameter.

## Protocol

JSON, one object per line, UTF-8, `"t"` names the message. Version 1. A line is at most 128 KB
(enough for a `data_set` or `data` carrying the largest hub data; an `instance` whose schema and hub
data together would not fit is sent without the data, followed by a `data` message); senders keep
batches under 32 KB.
A peer that sends a longer line is disconnected. Unknown message types are ignored; malformed or
invalid lines are dropped (the hub drops a connection after 50). Rates: a plugin handles up to 1000 hub
messages a second with bursts of 2000 (a preset applied to tens of instances is one `set` each, far
under it); a message over the rate is not carried out and gets an `ack` with `"what":"busy"`,
`"error":"busy, retry"` and its `req`. The hub takes up to 4000 periodic messages (`state`, `meters`,
`fp`) a second per connection with bursts of 8000; answers to requests are never dropped. Every hub
call that cannot queue its message returns an error (`HubError::Busy` for a full queue, `Invalid`
for a message that cannot be encoded in one line); nothing is lost silently.

Every id is checked (instance ids 32 lowercase hex, parameter ids 1 to 64 of `A-Za-z0-9_.-`), every
number must be finite and is clamped by the plugin, names are cut to 128 bytes, and a plugin never runs
commands, opens files or follows paths from a message.

### Plugin to hub

`hello`, first line on a connection:
```json
{"t":"hello","v":1,"pid":4242,"lib":"0.2.0"}
```

`instance`, one per instance, sent after `hello`, again when the description changes, and with
`prev` after an id change:
```json
{"t":"instance","id":"0123456789abcdef0011223344556677","serial":1,"slug":"fet76","name":"Topology FET-76",
 "version":"0.2.0","api":"VST3","sample_rate":48000.0,"latency":48,
 "params":[{"id":"input","name":"Input","kind":"float","default":0.5,"default_v":5.0,"min":0.0,"max":10.0,"automatable":true},
           {"id":"ratio","name":"Ratio","kind":"enum","default":0.0,"default_v":0.0,"min":0.0,"max":5.0,"steps":5,
            "choices":["4","8","12","20","All","Off"],"automatable":true}],
 "caps":["routes"],"inputs":[{"key":"sidechain","name":"Sidechain","max_sources":1}],
 "prev":"ffffffffffffffffffffffffffffffff","hub_data":"{\"name\":\"Lead vox\"}"}
```
`host_track` is in the message for hosts that report a track name; none does to nih-plug plugins today,
so it is absent. `caps` lists `routes` (takes incoming routes) and `blob` (keeps extra state for
snapshots). `default`/`min`/`max`/`default_v` give the range in real units.

`gone`:
```json
{"t":"gone","id":"0123456789abcdef0011223344556677"}
```

`state`, values that changed since the last report (`full` after `instance` and in answer to `get`):
```json
{"t":"state","items":[{"id":"0123456789abcdef0011223344556677","values":{"input":{"n":0.8,"v":8.0,"s":"8.0"}},"pending":["input"]}]}
```
`n` normalised, `v` real units, `s` the plugin's display string. `pending`: values from the hub the host
has not heard about yet. A person moving a control reaches the hub within one tick (50 ms).

`meters`, about 20 times a second when they change:
```json
{"t":"meters","items":[{"id":"0123456789abcdef0011223344556677","m":{"in_peak_db":-14.2,"out_peak_db":-9.8,"gr_db":3.1}}]}
```
Standard names: `in_peak_db`, `out_peak_db` (dBFS of the last block, floor -100), `gr_db` (gain
reduction, positive dB, dynamics plugins only). Others may appear; show them by name.

`fp`, stream fingerprints (see below):
```json
{"t":"fp","items":[{"id":"0123456789abcdef0011223344556677","b":[[17,"688ab5153547a4a4",4633,1],[17,"f82434ffc2965e8f",2494,3]]}]}
```
Entry: chunk number in its stream, chunk hash, length in frames, flags (1 evidence: finite, not
constant and not silent, see below; 2 output stream; 4 cut at the maximum length).

`result`, answer to `set` and `restore`, with the value before and the value now in effect for each
parameter, so the hub can build undo and history without reading first:
```json
{"t":"result","id":"0123456789abcdef0011223344556677","req":7,
 "applied":{"input":{"prev":{"n":0.5,"v":5.0,"s":"5.0"},"now":{"n":1.0,"v":10.0,"s":"10.0"}}},
 "refused":{"ratio":"bad_text"},"pending":true}
```
Reasons: `unknown`, `bad_value`, `bad_text`.

`snapshot`, answer to `snapshot`: every parameter in real units, plus the blob for plugins with `blob`:
```json
{"t":"snapshot","id":"0123456789abcdef0011223344556677","req":3,"values":{"input":5.0,"ratio":1.0}}
```

`routes`, the instance's incoming routes, after any change, after `instance` and in answer to `routes_get`:
```json
{"t":"routes","id":"0123456789abcdef0011223344556677","routes":[{"input":"sidechain","source":"aaaabbbbccccddddeeeeffff00001111","tap":"out ","band":{"lo_hz":80,"hi_hz":400},"amount":0.75}]}
```

`data`, the hub data kept in the instance, in answer to `data_get` and after a change:
```json
{"t":"data","id":"0123456789abcdef0011223344556677","data":"{\"name\":\"Lead vox\",\"role\":\"vocal\"}"}
```

`ack`, answer to `routes_set`, `routes_clear`, `data_set`, `data_clear`, `identify`, `reset_meters`:
```json
{"t":"ack","id":"0123456789abcdef0011223344556677","req":9,"what":"routes","ok":false,"error":"this plugin takes no routes"}
```

`pong`: `{"t":"pong","n":5}`

### Hub to plugin

```json
{"t":"welcome","v":1,"app":"Topology Cohort","version":"2.0.0"}
{"t":"ping","n":5}
{"t":"get","id":"0123456789abcdef0011223344556677"}
{"t":"set","id":"0123456789abcdef0011223344556677","req":5,"values":{"input":7.5,"mix":{"n":0.25},"ratio":"8"},"label":"Brighter"}
{"t":"identify","id":"0123456789abcdef0011223344556677"}
{"t":"clash","id":"0123456789abcdef0011223344556677"}
{"t":"snapshot","id":"0123456789abcdef0011223344556677","req":1}
{"t":"restore","id":"0123456789abcdef0011223344556677","req":2,"values":{"input":4.0},"label":"Checkpoint A"}
{"t":"routes_set","id":"0123456789abcdef0011223344556677","req":3,"routes":[{"input":"sidechain","source":"aaaabbbbccccddddeeeeffff00001111","tap":"in  ","amount":1}]}
{"t":"routes_clear","id":"0123456789abcdef0011223344556677","req":4}
{"t":"routes_get","id":"0123456789abcdef0011223344556677"}
{"t":"data_set","id":"0123456789abcdef0011223344556677","req":6,"data":"{\"name\":\"Lead vox\"}"}
{"t":"data_get","id":"0123456789abcdef0011223344556677"}
{"t":"data_clear","id":"0123456789abcdef0011223344556677","req":7}
{"t":"reset_meters","id":"0123456789abcdef0011223344556677","req":8}
```

- `set` values: a number is real units, `{"n": x}` normalised, a string is parsed by the plugin's own
  parser ("4:1", "2.5 kHz", "Hard"; at most 64 characters). At most 256 values; all of one `set` are
  one gesture. `label` is optional.
- `restore` goes through the same path as `set` (values in real units), then the blob if any.
- `identify` makes the instance's editor header show a flat orange-outlined "LINKED" tag for 1.6 s.
- `reset_meters` restarts the plugin's peak hold and averages (the kit plugins keep none on the plugin
  side, so it resets the link's peak readings).

### Routes

The destination plugin stores its incoming routes in its own project state and resolves them through
ij-tap; a routing matrix in the hub edits them over ij-link. A row:

| field | meaning |
| --- | --- |
| `input` | key of one of the destination's routable inputs (from its `instance` message) |
| `source` | instance id of the plugin that publishes the tap (32 lowercase hex) |
| `tap` | tap code: printable ASCII, 1 to 32 characters. By ij-tap's convention four characters, space padded (`"in  "`, `"out "`). Carried byte for byte: never trimmed, lowercased or otherwise changed |
| `band` | optional, opaque to ij-link. Convention: `{"lo_hz": 80, "hi_hz": 400}`, applied by the destination to the key before detection |
| `amount` | 0 to 1: how far the destination scales its own reaction (1 = as its own controls say) |
| `enabled` | default true |

Unknown extra fields are kept and passed through, so ij-tap can grow the row. A row is identified by
(destination, input, source, tap): one input can take several sources at once, unless the input states
`max_sources`. Lists are at most 64 rows. A plugin that takes no routes advertises no `routes`
capability and the hub refuses route edits for it (`HubError::NoRoutes`, "this plugin takes no routes");
the plugin refuses them too if one arrives. The seven kit plugins take no routes yet.

### Hub data

A string of at most 64 KB once JSON-encoded (the length of its escaped form without the quotes, so
quotes and backslashes count twice and control characters six times; `proto::hub_data_size`) that the
hub stores in a plugin (`data_set`) and gets back (`data_get`, and in
every `instance` message). The plugin saves it verbatim with its project and never interprets it, so the
hub's knowledge of a plugin (a name the person gave it in the console, its role, notes) survives without
the hub. An oversized string is refused with a clear error on both sides. The host is not told the
plugin's state changed, so the data is saved with the project's next save. The cap is on the encoded
size so that a value at the cap always fits in one line.

## Stream fingerprints: the exact algorithm

Plugins on one channel do not see the same block edges (nih-plug may split host blocks; Cohort works in
its own 512-sample chunks), so fingerprints are content-defined chunks of the sample stream. Each
participant chunks its input stream and, separately, its output stream:

Constants: `MIN = 256`, `MAX = 8192` frames, `CUT_MASK = 0xffc0000000000000` (top 10 bits),
`OFFSET = 0xcbf29ce484222325`, `PRIME = 0x00000100000001b3`, silence threshold bits `0x33d6bf95`
(1.0e-7). `splitmix(z)`: `z = (z ^ z>>30) * 0xbf58476d1ce4e5b9; z = (z ^ z>>27) * 0x94d049bb133111eb;
return z ^ z>>31` (all arithmetic mod 2^64). `GEAR[i] = splitmix((i + 1) * 0x9e3779b97f4a7c15)` for
i = 0..255 (`GEAR[0] = 0xe220a8397b1dcdaf`).

State per stream: `gear = 0`, `h = OFFSET`, `len = 0`, `loud = false`, `finite = true`,
`varies = false`, `prev_x = 0`, `channels` = channel count.
For every frame, with `b[c]` = the raw `f32` bit pattern of channel c's sample (no normalisation:
`-0.0`, denormals and NaN payloads hash as their bits):

```
x = 0u32
for c in 0..channels:
    x ^= rotate_left(b[c], (7 * c) mod 32)
    h = (h ^ b[c]) * PRIME            (b[c] widened to u64)
    loud |= (b[c] & 0x7fffffff) > 0x33d6bf95
    finite &= (b[c] & 0x7f800000) != 0x7f800000      (no NaN, no infinity)
varies |= len > 0 and x != prev_x                     (len before this frame is counted)
prev_x = x
byte = (x ^ x>>8 ^ x>>16 ^ x>>24) & 0xff
gear = (gear << 1) + GEAR[byte]
len += 1
if (len >= MIN and gear & CUT_MASK == 0) or len >= MAX:
    emit chunk(hash = splitmix(h ^ (len << 16) ^ channels), len,
               evidence = loud and finite and varies, forced = not the content test)
    h = OFFSET; len = 0; loud = false; finite = true; varies = false      (gear and prev_x carry on)
```

Bit k of `gear` depends only on the last k + 1 frames, so the cut test depends on the last 64 frames
and nothing earlier: two participants fed the same stream cut at the same frames once their first
shared content boundary has passed, whatever slice sizes they are fed in and wherever they started
listening. A change of channel count, and a pause in fingerprinting (no hub), start a new chunk.
Average chunk length is about 1300 frames.

A chunk is evidence (flag bit 0) only when every sample is finite, not every frame is the same (the
per-frame `x` changes at least once inside the chunk) and some sample is louder than the silence
threshold. Silence, DC, a held value, NaN and infinity never link. Change from the first version of
this document: flag bit 0 used to mean "some sample louder than the threshold"; it is now stricter.
The hashes, the chunk boundaries and the test vector below are unchanged; only chunks that are
constant or hold a NaN or infinity now carry flag 0 where they carried 1.

Test vector: the stereo signal from xorshift32 with seed `0x12345678` (`s ^= s<<13; s ^= s>>17; s ^= s<<5`,
sample = `(s >> 8) / 2^24 - 0.5`, left then right for each frame), 20000 frames. Its first input chunks:

| len | hash |
| --- | --- |
| 4633 | 688ab5153547a4a4 |
| 2494 | f82434ffc2965e8f |
| 712 | edec07f515135a32 |
| 1460 | de126cfd8f56a876 |

Tests feed streams in slices of 1, 7, 333, 512, 1000 and 4096 frames and get identical chunks, and a
listener that starts 12345 frames into the stream lines up with the full stream.

Cost: one multiply per sample per channel plus one shift-add per frame, only while a hub is connected.
A cheaper scheme with the same boundary independence was not found: per-block hashes are cheaper but
depend on block edges, which is the problem being solved.

## Chain matching

Plugin A feeds plugin B when A's output chunk hashes equal B's input chunk hashes. The matcher
(`ij_link::chain`) keeps 8 s of chunks:

- evidence for A: A's recent output chunks with the evidence flag; confidence(A to B) = distinct
  matched chunks / evidence;
- a match counts only when A's output chunk and B's input chunk reached the matcher within 300 ms of
  each other (reporting delay), so the same audio played at another time does not match;
- a link needs a run of at least 6 consecutive matched chunks of A (by chunk number) and confidence 0.6;
- bounds: at most 8 index entries per hash (the newest win), 4096 hits per pair, 2000 chunks per
  participant per second (the rest are dropped); removed participants' slots are reused;
- silence never links (silent chunks are not evidence and never hit); while a node has too little fresh
  evidence (its audio is silent or stopped) its last links are kept and marked `held`;
- a plugin that passes audio untouched (output = input) would make A match both B and C; the shortcut
  A to C is dropped because A to B to C explains it;
- each node gets at most one successor and one predecessor; ties keep the link that already existed;
- every participant appears in exactly one chain (a lone plugin is a chain of one).

A local participant (a Cohort strip) is a node too, under its own instance id; the hub reports where
each local node sits (chain, position).

Limits:
- A plugin from another maker between two Topology plugins changes the audio, so exact matching breaks
  there and the chain splits in two: `[FET-76, P-EQ 1A]` and `[Cohort]`. What the hub can still infer:
  each piece is internally ordered; a piece whose last node's output matches nothing is followed by
  something ij-link cannot see; a piece whose first node's input matches no Topology output is fed by
  the track source or by an unseen plugin. Grouping the pieces into one track needs another hint (the
  host's track name, when hosts give one, or the person). A fuzzy match on levels over time is possible
  later but is not in v1.
- Two channels carrying bit-identical audio through identical settings at the same moment (a duplicated
  track before any change, the same loop on two tracks in sync) cannot be told apart; the matcher still
  gives two chains of two, with an arbitrary but stable pairing, never one chain of four.
- Periodic audio: within one track a short loop does not confuse the matcher (tested). The same loop on
  two tracks offset in time stays apart only while the offset, modulo the loop length, is more than
  300 ms; closer than that it behaves like the in-sync case above.
- Tests: DC on two tracks and NaN on two tracks link nothing (no chunk is evidence); the same 1 s loop
  four times on one track gives a1 to b1; on two tracks 2.5 s apart it gives two separate chains; on two
  tracks in sync it gives two chains of two.
- Host-side processing between plugins (a per-slot wet/dry or gain in the host, a pre-fader send
  insert) changes the samples and breaks the link the same way a foreign plugin does.
- A bypassed plugin that the host stops calling produces no chunks; its links are held.

## Embedding the hub (Cohort 2)

```rust
use ij_link::hub::{Hub, HubOptions, Event};
let hub = Hub::start(HubOptions { app: "Topology Cohort".into(), version: VERSION.into(), ..Default::default() })?;
// from Cohort's own worker, about 20 times a second:
if hub.generation() != last_gen {
    last_gen = hub.generation();
    for e in hub.drain_events() { /* Added, Removed, IdChanged, DescriptionChanged, StateChanged,
                                     RoutesChanged, DataChanged, ChainsChanged, SetResult, Snapshot, Ack */ }
}
let list = hub.instances();          // Vec<InstanceInfo>: id, slug, name, params, values, meters, routes, ...
let chains = hub.chains();           // chains + where each local node sits (published about 5 times a second)
let req = hub.set(&id, &[("input".into(), SetValue::Plain(7.5))], "Brighter")?;   // answer: Event::SetResult
hub.restore(&id, &values, None, "Checkpoint A")?;
hub.snapshot(&id)?;                  // answer: Event::Snapshot
hub.set_routes(&id, routes)?;        // refused at once with HubError::NoRoutes / Invalid
hub.set_hub_data(&id, &json)?;
// one per strip, so strips appear in chains:
let node = hub.local_node(&strip_uuid_as_32_hex)?;
let mut fp = node.fingerprinter();   // move into the strip's audio side
// audio thread, every process call, any block size:
fp.input(&[left_in, right_in]); /* process */ fp.output(&[left_out, right_out]);
```

Rules that fit Cohort's hub (`crates/cohort-session/src/hub.rs`): ij-link owns its pipe threads; no
ij-link lock is held while the embedder's code runs (there are no callbacks at all); every hub call
copies or queues and returns at once (writes happen on the connection's thread). `Hub` is `Send + Sync`
and lives in an `Arc`; Cohort's `static GLOBAL: Mutex<Weak<Hub>>` hub can own an `Arc<ij_link::hub::Hub>`
started with its first strip and dropped with its last. A linked plugin maps naturally onto Cohort's
`Strip` adapter: `values()` from `InstanceInfo::values[..].v`, `apply()` to `Hub::set` with the
`SetResult` giving old and new values, `state()/restore()` to `snapshot`/`restore`, identity extras to
the hub data. Strip ids are uuids in Cohort; a local node needs a 32-hex form of the strip id.

## Adding the client to a plugin by hand

For a nih-plug plugin that does not use `ij_device_plugin!` (Pulsar, later others), with `ij-ui` as a
dependency:

```rust
use ij_ui::link::{Eff, LinkAudio, LinkParams, PluginLink};
struct MyPlugin { params: Arc<MyParams>, link: Arc<PluginLink>, link_params: Arc<LinkParams>, link_audio: LinkAudio, /* ... */ }
// Default:
let link = PluginLink::new(Self::CLAP_ID, Self::NAME, Self::VERSION, params.clone(), Some(meters.clone()));
link.set_reads_overrides(true);                 // only if the DSP reads parameters with .eff()
let link_params = LinkParams::new(params.clone(), link.clone());
let link_audio = link.audio();
// Plugin:
fn params(&self) -> Arc<dyn Params> { self.link_params.clone() }
fn filter_state(state: &mut PluginState) { ij_ui::link::filter_state(state) }
fn initialize(..) { ...; self.link.activate(ctx.plugin_api(), cfg.sample_rate, latency); }
fn process(..) {
    let settings = { let _s = self.link.scope(); self.params.to_settings() };   // reads with .eff()
    self.link_audio.input(&*buffer.as_slice());    // before processing in place
    /* process */
    self.link_audio.output(&*buffer.as_slice());
    // when latency changes: self.link.set_latency(samples)
}
// editor: ij_ui::create_editor_linked(.., Some(link)), or with your own editor call
// link.gui_frame(setter) at the start of every frame, draw inside link.scope(), and show a
// "linked" mark while link.identify_flash().
```

A plugin that takes routes implements the routes part of `ij_link::client::Source` (or wraps
`PluginLink`'s source) and calls `Link::routes_changed()` after it changes its own routes.

## What a plugin costs

- Idle (no hub): one thread per plugin binary, one wake every 2.5 s that lists one folder (a missing
  folder costs one failed directory open). Measured on this PC with two registered instances and no
  hub: 0.0 ms of CPU over 50 s (below the 15.6 ms resolution of the process timer), 2 threads in the
  process (the program's own and the link thread), 0.4 wakes a second.
- Audio thread with no hub: one relaxed atomic load per block for fingerprints, one for meters, and a
  thread-local pointer write around `to_dsp`; `.eff()` costs one atomic load per parameter read while no
  override is active.
- Binary size: about 0.6 MB more per plugin (4.69 MB to 5.31 MB for FET-76; the protocol's serde
  code is most of it).

## Not in v1

- Spectra from linked plugins: the hub reads ij-tap's audio taps for analysis instead.
- Host track names: nih-plug gives plugins none today; the field exists and stays absent.
- Telling the host about a hub `set` while the editor is closed: nih-plug offers no way (see above).
- Unix domain sockets (macOS, Linux): the transport trait is ready; only Windows named pipes exist.
- Fuzzy chain inference across foreign plugins.
- Undo inside the plugin for hub changes: with the editor open the host records the gesture; with it
  closed there is nothing to record into.

## Unverified

Everything here was tested with unit and integration tests, real named pipes, the plugins' standalone
builds and an offline VST3 host. Not tried in a real DAW from here:

- that VST3 and CLAP hosts take the GUI-thread gesture from `gui_frame` and echo it back (the same
  calls the plugins' own knobs make, so this is the path every knob move already uses);
- that a host's saved project carries the `ij-link` field and that `filter_state` runs on load in
  every host (nih-plug calls it on every state load; covered by a unit test of the conversion);
- the chain matcher on real sessions: block splitting, PDC, hosts that insert gain between slots,
  sandboxed plugin processes (the ancestor rule) and bridged 32-bit plugins;
- many instances (100+) on one connection in a real host: tests ran 40 instances on one connection
  (one preset set each, none throttled) and 3500 sets on one instance (every one answered: applied or busy);
- plugin hosts that run plugins in a low-integrity or AppContainer sandbox: the pipe's default
  mandatory label (medium) would refuse them, so such plugins would stay unconnected;
- the module pin on a real plugin unload while a folder scan is stuck (tested with a stalled scan in
  a test program, where the module is the program itself, not a plugin DLL).
