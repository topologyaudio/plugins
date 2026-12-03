# Licensing of the premium plugins

The free Topology plugins are GPL and have no checks of any kind. This page is about the premium
plugins only (today the creative suite, Pulsar and KeySlice; later Cohort). They are GPL too, with
a conventional lock screen that a membership opens. The lock is for honest users: the source is
public, so it can be removed by anyone who wants to, and there are no anti-tamper tricks and no
obfuscation.

It is not switched on yet. The signing key exists and its public half is compiled in (key
`2026a`), but until the remaining steps under "Switching it on" are done the server answers
"not configured", the launcher shows no account area and no plugin is marked premium.

## The policy: projects never break

An unlicensed premium plugin still loads its saved state and keeps processing audio. Only its
editor is covered by the lock screen. It does not mute, add noise or time out. A project made
while a membership was active plays back the same after the membership ends. The plugins contain
no network code; only the launcher talks to the network.

## How it works

```
 Launcher                 Browser                topologyaudio.com              Patreon
 (this computer)                                 /api/license (Netlify)
    |                                                  |                           |
    | 1. listens on 127.0.0.1:<port>, makes a random verifier                      |
    | 2. opens /start?port&challenge=sha256(verifier)&n                            |
    |----------------------->|------------------------>|                           |
    |                        |<-- 302 to Patreon's consent page (state sealed) ----|
    |                        |---------------------------------------------------->|
    |                        |<-- 302 /callback?code&state ------------------------|
    |                        |------------------------>| 3. exchanges the code --->|
    |                        |<-- 302 http://127.0.0.1:<port>/done?n&grant --------|
    |<-- GET /done?n&grant --|                         |                           |
    |--- "You can close this tab" ->|                  |                           |
    | 4. POST /redeem { grant, verifier } ------------>| 5. asks Patreon who this  |
    |                                                  |    is and what they pledge|
    |<-- { entitled, license, session, name } ---------|                           |
    | 6. writes license.json and session.json          |                           |
    |                                                                              |
    | later, when a signed-in launcher opens and the licence is due:               |
    | 7. POST /refresh { session } ------------------->| (same question to Patreon)|
    |<-- { entitled, license, session, name } ---------|                           |

 Plugin editor: reads license.json, checks the signatures with the public keys compiled into it,
 asks "is my product in a valid licence, and until when", and shows the lock screen when not.
 It never uses the network.
```

In words:

1. "Sign in with Patreon" in the launcher opens a listener on this computer only (127.0.0.1, a
   port Windows picks), makes a random verifier that never leaves the launcher, and a random
   number `n` for this one sign-in.
2. The browser goes to `topologyaudio.com/api/license/start` with the port, the SHA-256 of the
   verifier and `n`, and is sent on to Patreon's own consent page. The launcher never sees a
   Patreon password. The link is good for five minutes. `/start` also gives the browser a
   cookie (`tl_signin`: five minutes, HttpOnly, Secure, SameSite=Lax, only for `/callback`)
   that is an HMAC of the sealed state, so the server still stores nothing.
3. Patreon sends the browser back to the server. Without the cookie that belongs to that state
   (another browser, a replayed link) the server says so in words and goes no further: nothing is
   sent to Patreon or to the launcher's port. This binds a state to the browser that opened it; it
   does not stop one scripted client that keeps its own cookies, which only the rate limit bounds.
   With it, the server exchanges the code (once, with no retry)
   and sends the browser to `http://127.0.0.1:<port>/done?n=...&grant=...`. The launcher
   answers that one request with a plain page and closes the listener. A request without the
   right `n` gets a 404 and is not counted, so nothing else on the computer can end or spoil
   the sign-in; the wait has one overall limit of five minutes and can be cancelled at any time.
4. The launcher posts the grant and the verifier to `/redeem`. A grant is useless without the
   verifier of the launcher that started the sign-in, and it is only good for five minutes.
   Within those five minutes that launcher could redeem it more than once: the server keeps no
   state, so nothing makes a grant single-use. What is single-use is the authorisation code
   behind it, and that depends on Patreon refusing a code it has already exchanged, which has
   not been tried against the live service.
5. The server asks Patreon for the user's membership of the campaign and works out which
   products it unlocks (see "Products and tiers").
6. The answer holds a signed licence (only when the membership unlocks something), a session and
   the first name for "Signed in as". A Patreon licence is valid for 35 days.
7. A signed-in launcher renews when it is opened if the licence is more than 7 days old or has
   14 or fewer days left, and when "Renew now" is pressed. So an active member who opens the
   launcher now and then never sees the lock screen, and a computer that stays offline keeps
   working for up to 35 days.
8. A session lasts 90 days from its last renewal. After that, or when Patreon itself says the
   refresh token is finished (a 400 from its token endpoint whose JSON says `invalid_grant`, and
   nothing else: not a 401 or 403 from a changed client secret or a firewall, not any other 400,
   not a page that is not that JSON), the server answers with the explicit code
   `sign_in_again`; that code, and nothing else, makes the launcher drop the session. Any other
   failure (no connection, an error page from something in between, a bare 401 or 5xx) changes
   nothing on the computer.

Three details that keep a launcher from being stranded:

- The session holds Patreon's access token as well as its refresh token. While the access token
  has more than a day left (Patreon's last about a month) a renewal only asks the membership
  question with it: no token call, nothing rotates, and an answer lost on the way costs nothing.
  Only when the access token is used up or refused does the server use the refresh token.
- Patreon may replace the refresh token every time it is used. If Patreon answers the token
  refresh and then fails the membership question, the server still returns the new session, with
  `retry: true` instead of an answer about the membership. The launcher stores a returned
  session before it looks at anything else in the answer. Each request has one deadline (8
  seconds, inside Netlify's 10-second limit), and every call to Patreon gets only what is left of
  it, so the function always gets its answer out instead of being stopped half-way.
- The launcher writes a licence to disk only after it verifies against the keys compiled into
  that launcher and says it comes from Patreon. One that does not is not written, the licence
  already on disk stays, and the launcher says "This launcher cannot check the licence. Get the
  newest launcher." That happens only when the server signs with a key this build does not know
  (after the key was replaced).
- Two launchers open at once take turns: a launcher holds an operating-system lock on
  `session.lock` (next to `session.json`) while it talks to the server about the session and
  writes the files, so the second one sends the session the first one has just stored. Before it
  drops a refused session it reads `session.json` again and leaves it if something else has
  stored a newer one meanwhile.

The server keeps nothing: no database, no accounts. What has to survive between two requests
travels in blobs sealed with AES-256-GCM that only the server can open (the state, the grant and
the session).

## The licence (format 2)

A token is `base64url(payload) + "." + base64url(signature)`, unpadded, Ed25519, the signature
over the first part exactly as written. A payload:

```json
{ "v": 2, "typ": "topology.license", "kid": "2026a", "src": "patreon",
  "sub": "patreon:9f2c41d07ab3e655a1b2c3d4", "iat": 1800000000,
  "ent": [ { "p": "keyslice", "exp": 1803024000 }, { "p": "pulsar", "exp": 1803024000 } ] }
```

| Field | Rule |
| --- | --- |
| `v` | exactly `2`. Format 1 (`"ent": ["premium"]`) was never issued and is refused. |
| `typ` | exactly `"topology.license"`, so nothing else ever signed with the same key passes for a licence. |
| `kid` | names a key compiled into the verifier; the signature is checked with that key (`verify_strict`). |
| `src` | who vouched for it: `patreon` today, later a shop (`stripe`, `lemonsqueezy`), `purchase`, a Cohort tier. Lower-case letters, digits, `.`, `_`, `-`, at most 32. |
| `sub` | an opaque account id, 1 to 64 printable characters: for Patreon `patreon:` and 24 hex digits of an HMAC of the Patreon user id under `IJ_SUBJECT_KEY`. No name, no address, no Patreon id. Plugins do not read it. |
| `iat` | issue time, unix seconds. |
| `ent` | 1 to 64 entries, each a product id `p` (lower-case letters, digits, `.`, `_`, `-`, at most 40) and its end `exp` (after `iat`, at most 2^32-1). No product twice. A one-time purchase uses an end in 2100. |
| `crit` | optional list of field names the verifier must understand. Any name it does not know makes it refuse the token, so a later format can make a new field mandatory for old plugins (fail closed). |

Anything else in the payload or in an entry is ignored. Duplicate keys, floats, negative or huge
numbers, a third part, padding, a signature that is not exactly 64 bytes: refused. A token is at
most 8 KB.

What a plugin gets for its product id (`ij_license::Status`):

| Status | When | The plugin |
| --- | --- | --- |
| `Licensed { until, days_left }` | a valid token lists the product and its end is ahead | unlocked; footer note in the last 7 days |
| `Expired { since }` | the product's end has passed | lock: "Your licence needs renewing ..." |
| `NotIncluded` | valid tokens, none lists this product | lock: "Your membership does not include this plugin ..." |
| `ClockBehind` | issued more than a day after the time this computer shows | lock: "This computer's clock is behind ..." |
| `Missing` | no licence file | lock: "Sign in with Patreon in the Topology Launcher ..." |
| `Invalid` | a file, but no token in it verifies | lock: "The licence file on this computer could not be read ..." |
| `Checking` | `load` has not finished its first read of the file | nothing drawn for that frame (`LockAction::Checking`), shortcuts off; a repaint is asked for |

With several tokens the best answer wins (a licence with the later end, then the later expiry).

`kid` names the key, so a key can be replaced: the plugins and the launcher carry a list of
public keys (`crates/ij-license/keys/production.pub.json`). `2026a` stays in that list for as
long as any licence signed with it can still be valid.

### The licence file

`%APPDATA%\IronJaw\license.json` (the folder keeps its old name: installed copies use it):

```json
{ "v": 2, "tokens": [ "<token from patreon>", "<token from a shop>" ] }
```

At most 8 tokens and 64 KB. One token per source: the launcher replaces or removes only the
`patreon` one and leaves the others alone, including ones it cannot check (a newer key or source
from a newer launcher). A plugin accepts a product if any token grants it. So a second provider
needs no account linking and no database: its licence is simply another token in the file.

The launcher replaces or deletes the file only when it is genuinely damaged (not JSON, the wrong
shape, the never-issued format 1). A file from a newer launcher (a later `v`, more than 8 tokens,
more than 64 KB) is left exactly as it is and the launcher says "Get the newest launcher". A file
it cannot read just now (in use, no permission) is tried a few times and then left as it is with
"Try again in a moment". So other sources' tokens survive every launcher path.

### Checked off the audio thread

`ij_license::load(product)` never reads the disk on the calling thread. The file is read on a
short-lived background thread, the first time and then at most every 30 seconds, so a roaming
profile on a network share never stalls the editor; until the first read is in, the answer is
`Checking`. The lock it takes is held only to look at or store the cached result, never during a
read, and a reader thread that panics clears its "reading" flag on the way out (a drop guard), so
the next call simply tries again. Dates are compared with the clock on every call. It still takes
a lock and allocates, so call it from the editor only, never from `process()`. Nothing in the
verifier panics on any input (fuzzed in the tests). The audio path never looks at the licence.

## Products and tiers

The plugins only know their own product id (`ij_license::products::PULSAR`, `KEYSLICE`,
`COHORT`). Which membership or purchase unlocks which products is decided by the server, so
moving a plugin into another tier, adding a plugin to a suite or adding a provider needs no
plugin release. Existing licences pick up a change at their next renewal (within a week, or at
once with "Renew now").

For Patreon the server applies rules. Without `IJ_PATREON_RULES` there is one: an active patron
whose tier is in `IJ_PREMIUM_TIER_IDS` (if set) or who pledges at least `IJ_PREMIUM_MIN_CENTS`
(default 500) unlocks `IJ_PREMIUM_PRODUCTS` (default `pulsar,keyslice`). With several tiers:

```json
[ { "tiers": ["2053091"], "products": ["pulsar", "keyslice"] },
  { "tiers": ["<Cohort tier id>"], "products": ["pulsar", "keyslice", "cohort"] } ]
```

An active patron gets the products of every rule they match. A rule has either `tiers` (matches on
the tier) or `minCents` (matches on the amount), never both: a rule with both is refused at start.
Settings that cannot be read switch the service off (503 "not configured") rather than guess, and
the function log says why in one line that names the setting, never its value
(`licence service not configured: IJ_PATREON_RULES rule 2 sets both "tiers" and "minCents"; ...`).

Another provider (Stripe, Lemon Squeezy, a one-time purchase) is a new route in the function
that checks its own proof (a webhook-backed subscription lookup, a licence key) and calls
`licenseToken` with its own `src`, `sub` and products. A one-time purchase writes an end in
2100. The launcher stores it as one more token. Nothing in the plugins changes.

## A lapsed supporter

A Patreon member who cancels stays `active_patron` until the end of the paid period. The next
renewal after that gets no licence ("No active premium membership" in the launcher), and the
licence already on disk runs its course: at most 35 days after the last renewal. In the last 7
days the plugin footer says "Licence renews when you open the Topology Launcher (N days left)";
then the editor shows the lock screen with a button that opens the launcher, where "Open
Patreon" leads to the membership page. Rejoining and pressing "Check again" unlocks at once. A
declined payment that Patreon is retrying is treated like a lapse, so the licence on disk is
kept rather than withdrawn.

## Revocation and keys

- Revocation is by expiry: a licence on disk keeps working until its end (35 days at most for
  Patreon). Patreon ends a membership on refund or cancellation; the next renewal then issues
  nothing. To stop an account from getting licences at all (a shared session, a chargeback), add
  its `sub` (it is in the shared licence) to `IJ_REVOKED_SUBS`.
- Signing key: add the new public key next to `2026a` in `production.pub.json`, release the
  plugins and the launcher, then switch the server to the new private key and kid. Licences
  signed with `2026a` keep working until they run out.
- Session key: put the old value in `IJ_SESSION_KEY_PREVIOUS` and a new one in `IJ_SESSION_KEY`.
  Sessions and grants made under either still open; new ones are sealed with the new key. Drop
  the previous key after 90 days. Changing the key without that signs every launcher out.
- Subject key (`IJ_SUBJECT_KEY`): made once, never changed. It keys the account id; changing it
  gives everyone a new `sub` (only a revocation list would notice).

## Files on the user's computer

| File | Written by | Read by | What |
| --- | --- | --- | --- |
| `%APPDATA%\IronJaw\license.json` | launcher | premium plugins (through `ij-license`), launcher | `{ "v": 2, "tokens": [...] }` |
| `%APPDATA%\IronJaw\session.json` | launcher | launcher | the sealed session (wrapped with Windows data protection for this user), the first name, the last answer about the membership |
| `%APPDATA%\IronJaw\session.lock` | launcher | launcher | empty; locked while a launcher works on the two files above |
| `%APPDATA%\IronJaw\launcher.json` | launcher | launcher, lock screen | "check for updates when opened", and the launcher's own path so the lock screen can start it |

All three are per user and need no administrator rights. The elevated install step never reads
or writes them. "Sign out" deletes the session and the Patreon licence (and the licence file
when nothing else is left in it). A licence file can be copied to another computer and works
there until it runs out; sharing is not prevented beyond that (no device binding: it would be
trivial to remove from GPL code and would cost honest users on new or rebuilt computers).

Limits, plainly:

- **Sharing the session.** `session.json` lets a launcher renew for as long as the patron keeps
  paying. The session in it is wrapped with Windows' data protection (DPAPI, current user), so a
  copy of the file on another computer or under another Windows user cannot be unwrapped: that
  launcher shows "Not signed in" and asks for a sign-in. This stops copying the folder. It does
  not stop the patron themselves from unwrapping it on their own account on purpose and handing
  the session on (DPAPI protects against other users and machines, not against the user), and
  Patreon's own sign-in can of course be shared too. If Patreon rotates refresh tokens, two
  places renewing with one session end up refusing each other; that has not been checked.
- **A frozen clock.** A clock set back to before a licence was issued is caught (`ClockBehind`).
  A clock held still inside a licence's valid window is not: the plugins write nothing, so they
  have no memory of a later time. Such a computer keeps a licence alive offline for as long as
  its clock is held there.
- **The account id is personal data.** `sub` is a stable pseudonymous id (a keyed hash of the
  Patreon user id), so under GDPR-style rules it is personal data. It lives only in the user's
  own licence file (and in the sealed session on the same computer). The server keeps no copy;
  it appears on the server side only while a request is handled, and in `IJ_REVOKED_SUBS` if the
  owner puts it there.

## What is sent where

- A launcher that has never signed in sends nothing to topologyaudio.com.
- Sign-in: the browser carries the port and the challenge to topologyaudio.com and the usual
  OAuth exchange to Patreon. The launcher then sends the grant and the verifier.
- Renewal: the launcher sends the sealed session, and nothing else. This happens when a
  signed-in launcher is opened and the licence is due, which the account area says in so many
  words: "Signed-in launchers renew the licence with topologyaudio.com when opened."
- The server asks Patreon for: the user id, the full name (only the first name is passed on),
  and the membership of the campaign (status, pledged amount, tier). Not the email address.
- The server stores nothing. Netlify keeps its usual request logs (addresses and paths; the
  OAuth code appears in the `/callback` address and is single-use); how long is Netlify's
  policy, see Netlify's documentation and data processing terms. The function itself writes one
  log line only for a configuration problem, naming the setting and never its value.
- The plugins send nothing, ever.

The launcher only talks to `https://topologyaudio.com` for this (exact host, https, no port, no
redirects followed; `ij_license::site_host!` names it once). The old ironjawaudio.com is refused:
no launcher with licence code ever used it. As with the update list, only a `devtools` build or a
test can be pointed at a local server, and `tools/build_launcher.ps1` refuses to package such a
build.

On the server side, anyone can open `/start` and then call `/callback` with a made-up code, and
each such call that looks like a real code costs one request to Patreon. It has to keep the
cookie `/start` gave it (so a state cannot be handed to other browsers or replayed elsewhere),
but a script can do that, so these bound it: a code that cannot be one of Patreon's (empty, longer than 512 characters, not plain
printable characters) is refused without asking Patreon; a failed exchange is final, never
retried; and the function declares Netlify's rate limit for the whole route (20 requests a
minute per address). The rate-limit line follows Netlify's documentation and has not been tried
on Netlify yet: check it in the first deploy. The server's stand-in override (`PATREON_BASE`) is
honoured only when the function's own address is `http://127.0.0.1`, so a deployed site cannot
be made to send the client secret anywhere but patreon.com. The function sends no CORS headers,
so no web page can call `/redeem` or `/refresh` from a visitor's browser.

## At 10,000 supporters

- Requests: a sign-in is three function calls; a renewal is one, at most once a week per
  signed-in launcher that is opened. 10,000 active users is in the order of 40,000 calls and,
  at about a second each (mostly waiting on Patreon), around 10 to 15 compute hours a month.
  Check that against the Netlify plan of the day.
- Patreon: a renewal is usually one identity call (two or three when the access token has run
  out). That is a few calls a minute on average, far below any published limit. A burst (a
  release day) only renews launchers whose licence is due.
- No database to run, back up or breach. What scales with users is only function time.
- Support: a new or rebuilt computer is "Sign in with Patreon" again. Nothing to reset on the
  server.

## Where the code is

| Piece | Where |
| --- | --- |
| Licence format, verification, the per-user file, the site host | `crates/ij-license` (no network, verify only) |
| Lock screen and the "renews soon" footer note | `crates/ij-ui/src/lock.rs`, demo in `crates/ij-ui/examples/lock_demo.rs` |
| Sign-in, renewal, sign-out, the account area | `crates/ij-launcher/src/account.rs`, `gui.rs` |
| The server | `ironjaw-site/netlify/functions/license.mts` |
| Its tests, the stand-in Patreon, the local end-to-end run | `ironjaw-site/tests/` (`node --test`) |
| Key generation, the owner's setup window | `ironjaw-site/tools/make_license_key.mjs`, `tools/license-setup.ps1` |

In a premium plugin's editor, after the normal UI:

```rust
let status = ij_license::load(ij_license::products::PULSAR);
ij_ui::lock::lock_overlay(ui, &status, ij_ui::lock::LockInfo { plugin_name: "Topology Pulsar" });
if let Some(note) = ij_ui::lock::renewal_note(&status) { /* show it in the footer */ }
```

Pulsar vendors `ij-license` and `ij-ui` (`ironjaw-pulsar/tools/sync-ij.ps1`). A re-sync from
this version needs `ij_license::load()` changed to `ij_license::load(ij_license::products::PULSAR)`
in its editor (twice); it does not compile until then, on purpose. The new `LockAction::Checking`
(first read still running) compares unequal to `Unlocked`, so Pulsar's `!= Unlocked` check keeps
shortcuts off for that frame without a change.

## Switching it on

Only the owner does these. No private key or secret is stored in either repository.

Done (2026-12-02): the signing key `2026a` exists, and its public half is in
`crates/ij-license/keys/production.pub.json` (steps 2 and 5). Builds from that commit on accept
licences signed with it.

**Back up the `2026a` private key** (`license-signing-2026a.key` in `%USERPROFILE%\.ironjaw`)
somewhere offline, now. Released plugins carry only its public half. If the private key is lost,
nothing can sign `2026a` licences again: the fix is a new key id, its public key in
`production.pub.json`, and a new release of every premium plugin and the launcher before anyone
can be licensed again. `tools/license-setup.ps1` refuses to make a new key under `2026a` for
exactly this reason.

1. **Patreon OAuth client.** On Patreon's developer page create a client with the redirect URI
   `https://topologyaudio.com/api/license/callback` (API version 2). Note the client id and secret.
2. **Signing key.** (Done, kid `2026a`.) For another key later:
   `node tools/make_license_key.mjs <kid> <path outside the repositories>` in ironjaw-site. The
   private key is written to that path and is never printed. The script prints one line, the
   public key.
3. **Session key and subject key.** `tools/license-setup.ps1` in ironjaw-site makes both (32
   random bytes each) and keeps every setting in a folder only this Windows user can read.
4. **Netlify environment variables** for the site. Give each one the **Functions** scope only
   (not Builds, so the build and its logs never see them) and mark it **secret** (contains
   secret values), so it is hidden in the UI and in deploy logs:

   | Variable | Value |
   | --- | --- |
   | `PATREON_CLIENT_ID`, `PATREON_CLIENT_SECRET` | from step 1 |
   | `PATREON_CAMPAIGN_ID` | `1256161` (the campaign, still named IronJaw on Patreon) |
   | `IJ_PREMIUM_MIN_CENTS` | `500` (the default; the "Supporter" tier is 500 cents) |
   | `IJ_PREMIUM_TIER_IDS` | optional; `2053091` names the "Supporter" tier by id. If set it wins over the amount. (The "Free" tier is `11854408`.) |
   | `IJ_PREMIUM_PRODUCTS` | optional; default `pulsar,keyslice` |
   | `IJ_PATREON_RULES` | optional; several tiers (see "Products and tiers"). If set it replaces the three above. |
   | `IJ_LICENSE_SIGNING_KEY` | the content of the private key file from step 2 |
   | `IJ_LICENSE_KID` | `2026a` |
   | `IJ_SESSION_KEY` | from step 3 |
   | `IJ_SUBJECT_KEY` | from step 3; never change it |
   | `IJ_PUBLIC_BASE` | `https://topologyaudio.com` |
   | `IJ_PATREON_URL` | optional; the membership page that "Open Patreon" leads to |
   | `IJ_SESSION_KEY_PREVIOUS`, `IJ_REVOKED_SUBS` | optional; see "Revocation and keys" |

   While any required one is missing or unreadable every route answers 503 "not configured" and
   the launcher says "Premium sign-in is not switched on yet."
5. **Public key.** (Done for `2026a`.) The file `crates/ij-license/keys/production.pub.json`
   reads `{"2026a":"<base64>"}`; a test checks that every entry in it is a well-formed kid with
   a valid 32-byte Ed25519 public key, and that `2026a` is unchanged.
6. **Check the deploy.** `/api/license/join` answers 302 (503 before the variables are set).
   The rate limit (20 requests a minute per address) has not been tried on Netlify; check it from
   Git Bash, which should print about 20 times 302 and then 429:

   ```bash
   for i in $(seq 1 25); do curl -s -o /dev/null -w "%{http_code}\n" https://topologyaudio.com/api/license/join; done | sort | uniq -c
   ```

   Wait a minute afterwards (the window is 60 seconds) before signing in from the same address.
7. **Mark the plugins.** In the release list the launcher reads (`topology-manifest.json` of the
   GitHub release, from launcher 0.4.0 on; `manifest.json` stays as it is for launcher 0.2.1) add
   `"premium": true` to the premium plugins. The schema stays 1; older launchers ignore the
   field. From then on the launcher shows the account area after "Check for updates".

## What has and has not been tried against the real Patreon

Verified (2026-12-02, read-only, with the creator's own token):

- The identity endpoint, its `include` and `fields` parameters, and the fields the server reads:
  `data.id`, `data.attributes.full_name`, and in `included` the `member` entries with
  `attributes.patron_status`, `attributes.currently_entitled_amount_cents`,
  `relationships.campaign.data.id` and `relationships.currently_entitled_tiers.data[].id`.
- A user can be a member of other creators' campaigns, so matching on the campaign id is needed.
- With nothing entitled no tier objects are included, and that is not an error.
- The campaign id and the two tier ids above.

Not yet tried (taken from Patreon's API v2 documentation and community examples):

- The authorize address and its parameters, including the scope `identity identity.memberships`.
- The token exchange at `/api/oauth2/token` (form fields, the answer's field names, `expires_in`)
  for both the authorization code and the refresh token.
- That Patreon refuses an authorisation code it has already exchanged (see step 4 above: this
  is what makes a replayed sign-in link useless).
- That the access token from the code exchange can be used for the identity call straight away,
  and keeps working for later renewals until `expires_in`.
- Whether and how refresh tokens rotate, how long they live, and whether a second sign-in (a
  second computer) leaves the first computer's tokens working. The server always keeps the
  newest one it is given.
- What the identity document looks like for an active paying member (the sample was a lapsed
  one), in particular that `patron_status` reads `active_patron` and the amount is in cents;
  how an annual pledge, a free trial and a patron paying in another currency show up.
- What a free member or a follower looks like (`patron_status` may be empty).
- How Patreon answers a refused or revoked token (the server treats 400, 401 and 403 from the
  token endpoint as "sign in again").

Everything Patreon-specific is in one section of `license.mts`, so a difference found in the
first real sign-in is corrected in one place.

Not yet tried on Netlify: the function itself (it has only run under Node here), and the
`rateLimit` entry in its exported `config`.

## Trying it locally

- `node --test tests/license.test.mjs` in ironjaw-site: the function against a stand-in Patreon.
- `node tests/license_dev_server.mjs` starts the function with a stand-in Patreon and throwaway
  keys, and prints the address and the test public key. A launcher built with
  `--features devtools` (never released) takes them from `IJ_LAUNCHER_LICENSE_URL` and
  `IJ_LAUNCHER_LICENSE_KEYS`, and has `--sign-in` and `--renew` with a stand-in for the browser.
  `--license-status` and `--sign-out` exist in every build and use no network.
- The whole path in one go: `IJ_E2E_OSS=<this checkout> npm run test:e2e` in ironjaw-site builds
  that launcher and runs `tests/license_e2e.mjs` (plain `npm test` skips it and says so). It
  signs in, checks the file with `ij-license` (an ignored cargo test), renews, lets the pledge
  lapse, takes Patreon down, ages the session past 90 days and signs out.
- The lock screen can be looked at without a host: `cargo run -p ij-ui --example lock_demo -- missing`.
