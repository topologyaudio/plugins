use super::*;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

const NOW: u64 = 1_800_000_000;
const DAY: u64 = SECONDS_PER_DAY;
const PULSAR: &str = products::PULSAR;
const KEYSLICE: &str = products::KEYSLICE;
const COHORT: &str = products::COHORT;

/// A throwaway key that exists only in this test run.
fn test_key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn keys() -> KeySet {
    KeySet::empty().with("test-1", test_key(1).verifying_key().to_bytes())
}

fn sign_text(key: &SigningKey, text: &str) -> String {
    let payload = URL_SAFE_NO_PAD.encode(text);
    format!("{payload}.{}", URL_SAFE_NO_PAD.encode(key.sign(payload.as_bytes()).to_bytes()))
}

fn sign(key: &SigningKey, payload: &serde_json::Value) -> String {
    sign_text(key, &payload.to_string())
}

/// A format 2 payload from the Patreon source with the given products, all until `exp`.
fn payload(iat: u64, exp: u64, products: &[&str]) -> serde_json::Value {
    json!({
        "v": 2, "typ": "topology.license", "kid": "test-1", "src": "patreon", "sub": "patreon:0123456789abcdef01234567",
        "iat": iat, "ent": products.iter().map(|p| json!({ "p": p, "exp": exp })).collect::<Vec<_>>(),
    })
}

fn good() -> String {
    sign(&test_key(1), &payload(NOW - DAY, NOW + 34 * DAY + 100, &[PULSAR, KEYSLICE]))
}

#[test]
fn a_good_token_licenses_exactly_its_products() {
    let until = NOW + 34 * DAY + 100;
    assert_eq!(verify(&good(), &keys(), NOW, PULSAR), Status::Licensed { until, days_left: 34 });
    assert_eq!(verify(&good(), &keys(), NOW, KEYSLICE), Status::Licensed { until, days_left: 34 });
    assert_eq!(verify(&good(), &keys(), NOW + 34 * DAY, PULSAR), Status::Licensed { until, days_left: 0 });
    // a product it does not name is not included, however close the name
    for other in [COHORT, "Pulsar", "pulsar2", "puls", "", "premium"] {
        assert_eq!(verify(&good(), &keys(), NOW, other), Status::NotIncluded, "{other:?}");
    }
    let claims = verified_claims(&good(), &keys()).unwrap();
    assert_eq!((claims.src.as_str(), claims.sub.as_str(), claims.iat), ("patreon", "patreon:0123456789abcdef01234567", NOW - DAY));
    assert_eq!(claims.soonest_exp(), until);
    // unknown fields are ignored, at the top and in an entry
    let mut extra = payload(NOW, NOW + DAY, &[PULSAR]);
    extra["future"] = json!({ "anything": [1, 2, 3] });
    extra["ent"][0]["seats"] = json!(3);
    assert!(verify(&sign(&test_key(1), &extra), &keys(), NOW, PULSAR).is_licensed());
}

#[test]
fn each_product_has_its_own_end() {
    // e.g. a monthly suite next to a one-time purchase that never runs out (a date in 2100)
    let mut p = payload(NOW, NOW + 35 * DAY, &[PULSAR]);
    p["ent"] = json!([{ "p": "pulsar", "exp": NOW + 35 * DAY }, { "p": "cohort", "exp": 4_102_444_800u64 }]);
    let token = sign(&test_key(1), &p);
    assert_eq!(verify(&token, &keys(), NOW + 40 * DAY, PULSAR), Status::Expired { since: NOW + 35 * DAY });
    assert!(matches!(verify(&token, &keys(), NOW + 40 * DAY, COHORT), Status::Licensed { until: 4_102_444_800, .. }));
    // days_left for a far end does not wrap around
    let far = verify(&token, &keys(), NOW, COHORT);
    assert_eq!(far, Status::Licensed { until: 4_102_444_800, days_left: ((4_102_444_800 - NOW) / DAY) as u32 });
    let mut latest = payload(0, MAX_EXP, &[PULSAR]);
    latest["iat"] = json!(1);
    assert_eq!(verify(&sign(&test_key(1), &latest), &keys(), 2, PULSAR), Status::Licensed { until: MAX_EXP, days_left: ((MAX_EXP - 2) / DAY) as u32 });
}

#[test]
fn expired_is_told_apart_from_invalid() {
    let token = sign(&test_key(1), &payload(NOW - 40 * DAY, NOW - 5 * DAY, &[PULSAR]));
    assert_eq!(verify(&token, &keys(), NOW, PULSAR), Status::Expired { since: NOW - 5 * DAY });
    assert_eq!(verify(&token, &keys(), NOW, COHORT), Status::NotIncluded);
    // the very second it runs out
    assert_eq!(verify(&good(), &keys(), NOW + 34 * DAY + 100, PULSAR), Status::Expired { since: NOW + 34 * DAY + 100 });
}

#[test]
fn a_clock_set_back_before_the_issue_date_is_said_so() {
    // issued at NOW: a clock up to a day behind is tolerated, more is not
    let token = sign(&test_key(1), &payload(NOW, NOW + 35 * DAY, &[PULSAR]));
    assert!(verify(&token, &keys(), NOW - DAY + 1, PULSAR).is_licensed());
    assert!(verify(&token, &keys(), NOW - DAY, PULSAR).is_licensed());
    assert_eq!(verify(&token, &keys(), NOW - DAY - 1, PULSAR), Status::ClockBehind);
    assert_eq!(verify(&token, &keys(), 0, PULSAR), Status::ClockBehind);
    // a clock far ahead just looks like an expired licence (it renews once the clock is right)
    assert_eq!(verify(&token, &keys(), NOW + 400 * DAY, PULSAR), Status::Expired { since: NOW + 35 * DAY });
}

#[test]
fn wrong_key_tampering_and_garbage_are_invalid() {
    let p = || payload(NOW, NOW + DAY, &[PULSAR]);
    // signed with a key this build does not know
    assert_eq!(verify(&sign(&test_key(2), &p()), &keys(), NOW, PULSAR), Status::Invalid);
    // a kid that is not in the list
    let mut other = p();
    other["kid"] = "someone-else".into();
    assert_eq!(verify(&sign(&test_key(1), &other), &keys(), NOW, PULSAR), Status::Invalid);
    // an empty key list accepts nothing (this is how a build without a production key behaves)
    assert_eq!(verify(&good(), &KeySet::empty(), NOW, PULSAR), Status::Invalid);
    assert_eq!(verify(&good(), &KeySet::from_json("{}"), NOW, PULSAR), Status::Invalid);

    // the payload changed after signing: another product or a later expiry glued onto the old signature
    let token = good();
    let (_, signature) = token.split_once('.').unwrap();
    for forged in [payload(NOW, NOW + 4000 * DAY, &[PULSAR]), payload(NOW - DAY, NOW + 34 * DAY + 100, &[PULSAR, KEYSLICE, COHORT])] {
        let forged = URL_SAFE_NO_PAD.encode(forged.to_string());
        assert_eq!(verify(&format!("{forged}.{signature}"), &keys(), NOW, PULSAR), Status::Invalid);
    }
    // one character of the payload text changed (the signature covers the text as written)
    let mut flipped = token.clone().into_bytes();
    flipped[10] = if flipped[10] == b'A' { b'B' } else { b'A' };
    assert_eq!(verify(&String::from_utf8(flipped).unwrap(), &keys(), NOW, PULSAR), Status::Invalid);
    // one character of the signature changed, a third part, padding
    let mut flipped = token.clone().into_bytes();
    let last = flipped.len() - 2;
    flipped[last] = if flipped[last] == b'A' { b'B' } else { b'A' };
    assert_eq!(verify(&String::from_utf8(flipped).unwrap(), &keys(), NOW, PULSAR), Status::Invalid);
    assert_eq!(verify(&format!("{token}.e30"), &keys(), NOW, PULSAR), Status::Invalid);
    assert_eq!(verify(&format!("{token}=="), &keys(), NOW, PULSAR), Status::Invalid);

    for garbage in ["", ".", "a.b", "not a token", "e30.e30", "....", &"A".repeat(40_000), "\u{0}\u{1}.\u{2}", &format!("e30.{}", "A".repeat(86))] {
        assert_eq!(verify(garbage, &keys(), NOW, PULSAR), Status::Invalid, "{:?}", &garbage[..garbage.len().min(20)]);
    }
    // a payload with no signature part
    let text = URL_SAFE_NO_PAD.encode(p().to_string());
    assert_eq!(verify(&text, &keys(), NOW, PULSAR), Status::Invalid);
}

#[test]
fn every_rule_of_format_2_is_enforced() {
    let ok = |p: &serde_json::Value| verify(&sign(&test_key(1), p), &keys(), NOW, PULSAR);
    assert!(ok(&payload(NOW, NOW + DAY, &[PULSAR])).is_licensed());
    let changed = |field: &str, value: serde_json::Value| {
        let mut p = payload(NOW, NOW + DAY, &[PULSAR]);
        p[field] = value;
        p
    };
    let without = |field: &str| {
        let mut p = payload(NOW, NOW + DAY, &[PULSAR]);
        p.as_object_mut().unwrap().remove(field);
        p
    };
    // every field is required, except crit
    for field in ["v", "typ", "kid", "src", "sub", "iat", "ent"] {
        assert_eq!(ok(&without(field)), Status::Invalid, "without {field}");
    }
    assert!(ok(&without("crit")).is_licensed());
    // versions: format 1 (the premium-only token, never issued) and anything newer are refused
    for v in [json!(0), json!(1), json!(3), json!("2"), json!(2.0), json!(-2), json!(null)] {
        assert_eq!(ok(&changed("v", v.clone())), Status::Invalid, "v {v}");
    }
    let v1 = json!({ "v": 1, "kid": "test-1", "sub": "0123456789abcdef", "ent": ["premium"], "iat": NOW, "exp": NOW + DAY });
    assert_eq!(ok(&v1), Status::Invalid, "the old premium-only shape");
    // the type: nothing else signed with the same key passes for a licence
    for typ in [json!("topology.release"), json!("Topology.License"), json!(""), json!(5)] {
        assert_eq!(ok(&changed("typ", typ.clone())), Status::Invalid, "typ {typ}");
    }
    // source: a short lower-case id
    for src in [json!(""), json!("Patreon"), json!("pat reon"), json!("x".repeat(33)), json!(1)] {
        assert_eq!(ok(&changed("src", src.clone())), Status::Invalid, "src {src}");
    }
    for src in ["stripe", "lemonsqueezy", "purchase", "cohort-tier", "x".repeat(32).as_str()] {
        assert!(ok(&changed("src", json!(src))).is_licensed(), "src {src}");
    }
    // sub: opaque, printable, 1..=64
    for sub in [json!(""), json!("a b"), json!("é"), json!("x".repeat(65)), json!(7)] {
        assert_eq!(ok(&changed("sub", sub.clone())), Status::Invalid, "sub {sub}");
    }
    // times: whole non-negative seconds; every end after the issue time and no later than 2106
    for iat in [json!(-1), json!(1.5), json!("1800000000"), json!(1e30)] {
        assert_eq!(ok(&changed("iat", iat.clone())), Status::Invalid, "iat {iat}");
    }
    for exp in [json!(NOW), json!(NOW - 1), json!(MAX_EXP + 1), json!(u64::MAX), json!(-5), json!(1.8e9)] {
        assert_eq!(ok(&changed("ent", json!([{ "p": "pulsar", "exp": exp }]))), Status::Invalid, "exp {exp}");
    }
    // entitlements: 1..=64 entries, valid product ids, no product twice, objects of the right shape
    let many: Vec<_> = (0..MAX_ENTITLEMENTS).map(|i| json!({ "p": format!("p{i}"), "exp": NOW + DAY })).collect();
    assert_eq!(ok(&changed("ent", json!(many.clone()))), Status::NotIncluded, "64 entries are fine");
    let mut too_many = many;
    too_many.push(json!({ "p": "pulsar", "exp": NOW + DAY }));
    for ent in [
        json!([]),
        json!(too_many),
        json!(["pulsar"]),
        json!([{ "p": "pulsar" }]),
        json!([{ "exp": NOW + DAY }]),
        json!([{ "p": "Pulsar", "exp": NOW + DAY }]),
        json!([{ "p": "-pulsar", "exp": NOW + DAY }]),
        json!([{ "p": "pul sar", "exp": NOW + DAY }]),
        json!([{ "p": "x".repeat(41), "exp": NOW + DAY }]),
        json!([{ "p": "pulsar", "exp": NOW + DAY }, { "p": "pulsar", "exp": NOW + 2 * DAY }]),
        json!({ "pulsar": NOW + DAY }),
        json!(null),
    ] {
        assert_eq!(ok(&changed("ent", ent.clone())), Status::Invalid, "ent {ent}");
    }
    // crit: a token that needs a field this verifier does not know is refused (a later format can
    // make a field mandatory that way); naming known fields is harmless
    assert!(ok(&changed("crit", json!(["ent", "exp"]))).is_licensed());
    for crit in [json!(["device"]), json!(["ent", "seats"]), json!("ent"), json!([1])] {
        assert_eq!(ok(&changed("crit", crit.clone())), Status::Invalid, "crit {crit}");
    }
}

#[test]
fn duplicate_fields_in_the_payload_are_refused() {
    // a payload that says two different things about one field is not a licence
    let text = format!(
        r#"{{"v":2,"typ":"topology.license","kid":"test-1","src":"patreon","sub":"s","iat":{NOW},"iat":0,"ent":[{{"p":"pulsar","exp":{}}}]}}"#,
        NOW + DAY
    );
    assert_eq!(verify(&sign_text(&test_key(1), &text), &keys(), NOW, PULSAR), Status::Invalid);
    let text = format!(
        r#"{{"v":2,"typ":"topology.license","kid":"test-1","src":"patreon","sub":"s","iat":{NOW},"ent":[{{"p":"pulsar","exp":{},"exp":{}}}]}}"#,
        NOW + DAY,
        u32::MAX
    );
    assert_eq!(verify(&sign_text(&test_key(1), &text), &keys(), NOW, PULSAR), Status::Invalid);
}

#[test]
fn a_token_made_by_the_server_code_verifies_here() {
    // Produced by the licence function's signer (ironjaw-site netlify/functions/license.mts,
    // `signLicenseToken`) with the seed [7; 32] and kid "golden"; the site's tests check that the
    // function still produces exactly this text. Ed25519 signatures are deterministic.
    const GOLDEN: &str = "eyJ2IjoyLCJ0eXAiOiJ0b3BvbG9neS5saWNlbnNlIiwia2lkIjoiZ29sZGVuIiwic3JjIjoicGF0cmVvbiIsInN1YiI6InBhdHJlb246MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3IiwiaWF0IjoxODAwMDAwMDAwLCJlbnQiOlt7InAiOiJwdWxzYXIiLCJleHAiOjE4MDMwMjQwMDB9LHsicCI6ImtleXNsaWNlIiwiZXhwIjoxODAzMDI0MDAwfV19.N7T6FVml1Z3HAeGdfrGW_Flvo0FeFLimguEi0g8QAkZNm4Rril9bUyrQ_B4OG806LyYy3q-tq99bxME5SRLjBw";
    let golden = KeySet::from_json(r#"{ "golden": "6kpsY+KcUgq+9VB7Ey7F+ZVHdq6+vnuSQh7qaRRG0iw=" }"#);
    assert_eq!(golden.get("golden"), Some(&test_key(7).verifying_key().to_bytes()));
    assert_eq!(verify(GOLDEN, &golden, NOW, PULSAR), Status::Licensed { until: 1_803_024_000, days_left: 35 });
    assert_eq!(verify(GOLDEN, &golden, NOW, KEYSLICE), Status::Licensed { until: 1_803_024_000, days_left: 35 });
    assert_eq!(verify(GOLDEN, &golden, NOW, COHORT), Status::NotIncluded);
    // and this crate's own signing (in these tests) gives the same text for the same claims
    let text = r#"{"v":2,"typ":"topology.license","kid":"golden","src":"patreon","sub":"patreon:0123456789abcdef01234567","iat":1800000000,"ent":[{"p":"pulsar","exp":1803024000},{"p":"keyslice","exp":1803024000}]}"#;
    assert_eq!(sign_text(&test_key(7), text), GOLDEN);
}

#[test]
fn several_keys_are_supported() {
    let both = KeySet::empty()
        .with("old", test_key(7).verifying_key().to_bytes())
        .with("test-1", test_key(1).verifying_key().to_bytes());
    assert!(verify(&good(), &both, NOW, PULSAR).is_licensed());
    let mut old = payload(NOW, NOW + DAY, &[PULSAR]);
    old["kid"] = "old".into();
    assert!(verify(&sign(&test_key(7), &old), &both, NOW, PULSAR).is_licensed());
    // a token cannot pick another key's id for itself
    assert_eq!(verify(&sign(&test_key(1), &old), &both, NOW, PULSAR), Status::Invalid);

    // the pasted form: { kid: base64 key }, standard or url-safe alphabet, padded or not
    use base64::engine::general_purpose::STANDARD;
    let public = test_key(1).verifying_key().to_bytes();
    let json = json!({ "test-1": STANDARD.encode(public), "bad": "AAAA", "": STANDARD.encode(public) });
    let parsed = KeySet::from_json(&json.to_string());
    assert_eq!(parsed.0.len(), 1);
    assert!(verify(&good(), &parsed, NOW, PULSAR).is_licensed());
    assert!(verify(&good(), &KeySet::from_json(&json!({ "test-1": URL_SAFE_NO_PAD.encode(public) }).to_string()), NOW, PULSAR).is_licensed());
    assert!(KeySet::from_json("not json").is_empty());
}

#[test]
fn every_production_key_is_a_well_formed_public_key() {
    // keys/production.pub.json is edited by hand. Every entry in it must survive parsing:
    // a kid of the allowed form (letters, digits, dot, underscore, hyphen; 1 to 40 long)
    // and a value that is a valid 32-byte Ed25519 public key.
    let text = include_str!("../keys/production.pub.json");
    let written: std::collections::BTreeMap<String, String> = serde_json::from_str(text).expect("production.pub.json is not a { kid: key } object");
    let parsed = production_keys();
    assert_eq!(parsed.0.len(), written.len(), "an entry in production.pub.json was dropped: not a 32-byte key?");
    for (kid, key) in &parsed.0 {
        let allowed = (1..=40).contains(&kid.len()) && kid.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'));
        assert!(allowed, "kid {kid:?} is not of the allowed form");
        assert!(VerifyingKey::from_bytes(key).is_ok(), "the key for {kid:?} is not a valid Ed25519 public key");
        assert!(key.iter().any(|b| *b != 0), "the key for {kid:?} is all zeros");
    }
    // the key in place since 2026-12-02, unchanged: licences signed with it keep verifying
    use base64::engine::general_purpose::STANDARD;
    assert_eq!(parsed.get("2026a").map(|k| STANDARD.encode(k)).as_deref(), Some("VIBXMY/ZccO+vQMm6lzxVR0Qn9ZGTSW/zAeAyQRpmoU="));
    // a licence signed with anything else (here: this test's throwaway key, even under the
    // production kid) is not accepted by the production list
    assert_eq!(verify(&good(), parsed, NOW, PULSAR), Status::Invalid);
    let mut posing = payload(NOW, NOW + DAY, &[PULSAR]);
    posing["kid"] = "2026a".into();
    assert_eq!(verify(&sign(&test_key(1), &posing), parsed, NOW, PULSAR), Status::Invalid);
}

#[test]
fn an_empty_key_list_verifies_nothing() {
    // how a build with no key in it behaves: no licence is valid, whatever it says
    for empty in [KeySet::empty(), KeySet::from_json("{}"), KeySet::from_json(""), KeySet::default()] {
        assert!(empty.is_empty());
        assert_eq!(verify(&good(), &empty, NOW, PULSAR), Status::Invalid);
        assert_eq!(verified_claims(&good(), &empty), None);
    }
}

#[test]
fn several_licences_combine_and_the_best_answer_wins() {
    let patreon = verified_claims(&sign(&test_key(1), &payload(NOW - DAY, NOW + 30 * DAY, &[PULSAR, KEYSLICE])), &keys()).unwrap();
    let mut shop = payload(NOW - 10 * DAY, 4_102_444_800, &[COHORT, PULSAR]);
    shop["src"] = "lemonsqueezy".into();
    let shop = verified_claims(&sign(&test_key(1), &shop), &keys()).unwrap();
    let old = verified_claims(&sign(&test_key(1), &payload(NOW - 90 * DAY, NOW - 50 * DAY, &[PULSAR, COHORT])), &keys()).unwrap();
    let both = [patreon.clone(), shop.clone(), old.clone()];
    assert!(matches!(status_of(&both, PULSAR, NOW), Status::Licensed { until: 4_102_444_800, .. }), "the later end wins");
    assert_eq!(status_of(&both, KEYSLICE, NOW), Status::Licensed { until: NOW + 30 * DAY, days_left: 30 });
    assert!(matches!(status_of(&both, COHORT, NOW), Status::Licensed { .. }));
    assert_eq!(status_of(&both, "other", NOW), Status::NotIncluded);
    assert_eq!(status_of(&[patreon.clone(), old.clone()], COHORT, NOW), Status::Expired { since: NOW - 50 * DAY });
    assert_eq!(status_of(&[], PULSAR, NOW), Status::Missing);
    // expired beats not included; the later of two expiries is reported
    let older = verified_claims(&sign(&test_key(1), &payload(NOW - 99 * DAY, NOW - 60 * DAY, &[PULSAR])), &keys()).unwrap();
    assert_eq!(status_of(&[older, old], PULSAR, NOW), Status::Expired { since: NOW - 50 * DAY });
    // the ranking itself
    let order = [Status::Licensed { until: 1, days_left: 0 }, Status::Expired { since: 1 }, Status::ClockBehind, Status::NotIncluded, Status::Invalid, Status::Missing];
    for (i, a) in order.iter().enumerate() {
        for b in &order[i..] {
            assert_eq!(a.better(*b), *a, "{a:?} vs {b:?}");
            assert_eq!(b.better(*a), *a, "{b:?} vs {a:?}");
        }
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ij-license-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn file_with(tokens: &[String]) -> String {
    json!({ "v": 2, "tokens": tokens }).to_string()
}

#[test]
fn files_missing_good_damaged_and_oversized() {
    let dir = temp_dir("files");
    let file = dir.join("license.json");
    assert_eq!(load_from(&file, &keys(), NOW, PULSAR), Status::Missing);

    std::fs::write(&file, json!({ "v": 2, "tokens": [good()], "written_by": "launcher 0.4.0" }).to_string()).unwrap();
    assert!(load_from(&file, &keys(), NOW, PULSAR).is_licensed());
    assert_eq!(load_from(&file, &keys(), NOW, COHORT), Status::NotIncluded);
    assert_eq!(read_tokens(&file).unwrap(), vec![good()]);
    assert!(matches!(load_from(&file, &keys(), NOW + 400 * DAY, PULSAR), Status::Expired { .. }));
    assert_eq!(load_from(&file, &KeySet::empty(), NOW, PULSAR), Status::Invalid);

    // one good token among broken ones is enough; none at all is invalid
    std::fs::write(&file, file_with(&["junk".into(), good(), sign(&test_key(9), &payload(NOW, NOW + DAY, &[COHORT]))])).unwrap();
    assert!(load_from(&file, &keys(), NOW, PULSAR).is_licensed());
    assert_eq!(load_from(&file, &keys(), NOW, COHORT), Status::NotIncluded, "the cohort token is signed by a stranger");
    std::fs::write(&file, file_with(&["junk".into()])).unwrap();
    assert_eq!(load_from(&file, &keys(), NOW, PULSAR), Status::Invalid);

    for damaged in [
        "".to_string(),
        "{".into(),
        "{}".into(),
        json!({ "tokens": [good()] }).to_string(),
        json!({ "v": 1, "tokens": [good()] }).to_string(),
        json!({ "v": 2, "tokens": good() }).to_string(),
        json!({ "license": good() }).to_string(), // the format 1 file
        json!({ "v": 2, "tokens": vec![good(); MAX_TOKENS + 1] }).to_string(),
        "plain text".into(),
    ] {
        std::fs::write(&file, &damaged).unwrap();
        assert_eq!(load_from(&file, &keys(), NOW, PULSAR), Status::Invalid, "{damaged:?}");
    }
    std::fs::write(&file, file_with(&vec![good(); MAX_TOKENS])).unwrap();
    assert!(load_from(&file, &keys(), NOW, PULSAR).is_licensed(), "eight tokens are fine");
    // over 64 KB: not read at all, even if what is inside would be fine
    let padded = json!({ "v": 2, "tokens": [good()], "padding": "x".repeat(MAX_LICENSE_FILE_BYTES as usize) });
    std::fs::write(&file, padded.to_string()).unwrap();
    assert_eq!(load_from(&file, &keys(), NOW, PULSAR), Status::Invalid);
    // a folder where the file should be
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    assert_eq!(load_from(&file, &keys(), NOW, PULSAR), Status::Invalid);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nothing_panics_on_arbitrary_input() {
    // a small deterministic fuzz: random bytes, random edits of a good token, random JSON-ish
    // payloads under a valid signature. The verifier must answer, never panic.
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let base = good();
    let pieces = ["{", "}", "[", "]", "\"v\":2", "\"ent\":", "\"p\":\"pulsar\"", "\"exp\":", "1e999", "-0", ",", ":", "null", "\"\\u0000\"", "18446744073709551616"];
    for round in 0..600 {
        let token = match round % 3 {
            0 => (0..(next() % 300)).map(|_| (next() % 256) as u8 as char).collect::<String>(),
            1 => {
                let mut bytes = base.clone().into_bytes();
                for _ in 0..(1 + next() % 4) {
                    let at = (next() as usize) % bytes.len();
                    bytes[at] = b"ABCxyz019-_.=+/"[(next() % 15) as usize];
                }
                String::from_utf8_lossy(&bytes).into_owned()
            }
            _ => {
                let text: String = (0..(next() % 20)).map(|_| pieces[(next() as usize) % pieces.len()]).collect();
                sign_text(&test_key(1), &text)
            }
        };
        let status = verify(&token, &keys(), next() % (MAX_EXP + 10), PULSAR);
        if round % 3 != 1 {
            assert!(!status.is_licensed(), "{token:?}");
        }
    }
    for unix in [0, 1, MAX_EXP, u64::MAX / 2, u64::MAX] {
        let _ = date_text(unix);
    }
}

#[test]
fn load_reads_once_then_rereads_in_the_background() {
    // the cache, with a reader that counts and can be slow, and a short interval
    static CACHE: Mutex<Cache> = Mutex::new(Cache { read: None, reading: false });
    static READS: AtomicUsize = AtomicUsize::new(0);
    static SLOW: AtomicUsize = AtomicUsize::new(0);
    fn reader() -> Result<Vec<Claims>, Status> {
        let n = READS.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(SLOW.load(Ordering::SeqCst) as u64));
        if n == 0 {
            Err(Status::Missing)
        } else {
            Ok(vec![verified_claims(&good(), &keys()).unwrap()])
        }
    }
    let every = Duration::from_millis(200);
    // the first call does not read on the calling thread, even from a slow disk: "checking"
    // until the background read is in, and only one read however often it is asked
    SLOW.store(300, Ordering::SeqCst);
    let began = Instant::now();
    for _ in 0..50 {
        assert_eq!(cached(&CACHE, reader, every, PULSAR, NOW), Status::Checking);
    }
    assert!(began.elapsed() < Duration::from_millis(150), "the editor waited {:?} for the first read", began.elapsed());
    std::thread::sleep(Duration::from_millis(450));
    SLOW.store(0, Ordering::SeqCst);
    assert_eq!(cached(&CACHE, reader, every, PULSAR, NOW), Status::Missing);
    assert_eq!(READS.load(Ordering::SeqCst), 1);
    // within the interval: no read at all
    for _ in 0..100 {
        assert_eq!(cached(&CACHE, reader, every, PULSAR, NOW), Status::Missing);
    }
    assert_eq!(READS.load(Ordering::SeqCst), 1);
    // after it, a slow disk: the caller gets the last answer at once and the read happens elsewhere, once
    std::thread::sleep(Duration::from_millis(250));
    SLOW.store(400, Ordering::SeqCst);
    let began = Instant::now();
    for _ in 0..50 {
        assert_eq!(cached(&CACHE, reader, every, PULSAR, NOW), Status::Missing);
    }
    assert!(began.elapsed() < Duration::from_millis(150), "the editor waited {:?} for the disk", began.elapsed());
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(READS.load(Ordering::SeqCst), 2, "exactly one background read");
    // its result is used from then on, and dates are compared with the time of each call
    assert!(cached(&CACHE, reader, every, PULSAR, NOW).is_licensed());
    assert_eq!(cached(&CACHE, reader, every, PULSAR, NOW + 400 * DAY), Status::Expired { since: NOW + 34 * DAY + 100 });
    assert_eq!(cached(&CACHE, reader, every, COHORT, NOW), Status::NotIncluded);
}

#[test]
fn a_reader_that_panics_does_not_leave_the_cache_stuck() {
    static CACHE: Mutex<Cache> = Mutex::new(Cache { read: None, reading: false });
    static READS: AtomicUsize = AtomicUsize::new(0);
    fn reader() -> Result<Vec<Claims>, Status> {
        if READS.fetch_add(1, Ordering::SeqCst) == 0 {
            panic!("a read that blows up (expected in this test)");
        }
        Ok(vec![verified_claims(&good(), &keys()).unwrap()])
    }
    let every = Duration::from_millis(100);
    assert_eq!(cached(&CACHE, reader, every, PULSAR, NOW), Status::Checking);
    std::thread::sleep(Duration::from_millis(200));
    assert!(!lock(&CACHE).reading, "the drop guard cleared the flag");
    // the next call starts a new read, which succeeds
    assert_eq!(cached(&CACHE, reader, every, PULSAR, NOW), Status::Checking);
    std::thread::sleep(Duration::from_millis(200));
    assert!(cached(&CACHE, reader, every, PULSAR, NOW).is_licensed());
    assert_eq!(READS.load(Ordering::SeqCst), 2);
}

#[test]
fn the_launcher_can_tell_a_damaged_file_from_one_it_must_not_touch() {
    let dir = temp_dir("problems");
    let file = dir.join("license.json");
    assert_eq!(read_licence_file(&file), Err(FileProblem::Missing));
    std::fs::write(&file, file_with(&[good()])).unwrap();
    assert_eq!(read_licence_file(&file), Ok(vec![good()]));
    // a newer launcher wrote it: never replaced by this one
    for newer in [
        json!({ "v": 3, "tokens": [good()] }).to_string(),
        json!({ "v": 3, "anything": "else" }).to_string(),
        json!({ "v": 2, "tokens": vec![good(); MAX_TOKENS + 1] }).to_string(),
        json!({ "v": 2, "tokens": [good()], "padding": "x".repeat(MAX_LICENSE_FILE_BYTES as usize) }).to_string(),
    ] {
        std::fs::write(&file, &newer).unwrap();
        assert_eq!(read_licence_file(&file), Err(FileProblem::Newer), "{}", &newer[..newer.len().min(60)]);
        assert_eq!(load_from(&file, &keys(), NOW, PULSAR), Status::Invalid, "plugins cannot use it either");
    }
    // genuinely damaged: may be replaced
    for damaged in ["", "{", "[]", "plain text", r#"{"v":2}"#, r#"{"v":2,"tokens":"x"}"#, r#"{"v":2,"tokens":[1]}"#, r#"{"license":"x"}"#, r#"{"v":1,"tokens":[]}"#, r#"{"v":"2","tokens":[]}"#] {
        std::fs::write(&file, damaged).unwrap();
        assert_eq!(read_licence_file(&file), Err(FileProblem::Damaged), "{damaged:?}");
    }
    // something else in its place (a folder): not readable, and not damaged either
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    assert_eq!(read_licence_file(&file), Err(FileProblem::Unreadable));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_token_must_be_exactly_as_issued() {
    let token = good();
    assert!(verify(&token, &keys(), NOW, PULSAR).is_licensed());
    // anything around it: refused (the launcher stores tokens exactly as the server sent them)
    for wrapped in [format!(" {token}"), format!("{token} "), format!("{token}
"), format!("	{token}"), format!("{token}
")] {
        assert_eq!(verify(&wrapped, &keys(), NOW, PULSAR), Status::Invalid, "{:?}", &wrapped[wrapped.len() - 3..]);
    }
    // non-canonical base64 (spare bits set in the last character): refused even when the
    // signature is made over exactly that text
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let spare = |text: &str| {
        // set the lowest bit of the last character: a spare bit when the length is not a multiple of 4
        let mut bytes = text.as_bytes().to_vec();
        let last = bytes.len() - 1;
        let index = alphabet.iter().position(|c| *c == bytes[last]).unwrap();
        bytes[last] = alphabet[index | 1];
        String::from_utf8(bytes).unwrap()
    };
    // a payload whose base64 has spare bits (its length is not a multiple of 3 bytes)
    let mut p = payload(NOW, NOW + DAY, &[PULSAR]);
    while p.to_string().len() % 3 == 0 {
        p["pad"] = json!(format!("{}x", p["pad"].as_str().unwrap_or("")));
    }
    let canonical = URL_SAFE_NO_PAD.encode(p.to_string());
    let odd = spare(&canonical);
    assert_ne!(odd, canonical, "the last character carries spare bits");
    let signed_odd = format!("{odd}.{}", URL_SAFE_NO_PAD.encode(test_key(1).sign(odd.as_bytes()).to_bytes()));
    assert_eq!(verify(&signed_odd, &keys(), NOW, PULSAR), Status::Invalid, "payload with spare bits set");
    let signed = format!("{canonical}.{}", URL_SAFE_NO_PAD.encode(test_key(1).sign(canonical.as_bytes()).to_bytes()));
    assert!(verify(&signed, &keys(), NOW, PULSAR).is_licensed());
    // the signature: 64 bytes are 86 characters with 4 spare bits in the last one
    let (head, signature) = signed.split_once('.').unwrap();
    let odd_signature = spare(signature);
    assert_ne!(odd_signature, signature);
    assert_eq!(verify(&format!("{head}.{odd_signature}"), &keys(), NOW, PULSAR), Status::Invalid, "signature with spare bits set");
}

#[test]
fn small_order_public_keys_are_never_used() {
    // the identity point: with a non-strict check, R = identity and s = 0 "verify" any message
    let mut identity = [0u8; 32];
    identity[0] = 1;
    assert!(VerifyingKey::from_bytes(&identity).unwrap().is_weak());
    let weak = KeySet::empty().with("weak", identity);
    assert!(weak.is_empty(), "with() leaves a small-order key out");
    use base64::engine::general_purpose::STANDARD;
    assert!(KeySet::from_json(&json!({ "weak": STANDARD.encode(identity) }).to_string()).is_empty(), "from_json leaves it out");
    // and a token built for it is refused, even by a key set that somehow holds the key
    let forced = KeySet(vec![("weak".to_string(), identity)]);
    let mut p = payload(NOW, NOW + DAY, &[PULSAR]);
    p["kid"] = "weak".into();
    let text = URL_SAFE_NO_PAD.encode(p.to_string());
    let mut signature = [0u8; 64];
    signature[0] = 1; // R = identity, s = 0
    assert_eq!(verify(&format!("{text}.{}", URL_SAFE_NO_PAD.encode(signature)), &forced, NOW, PULSAR), Status::Invalid);
}

#[test]
fn the_launcher_record_is_only_believed_when_the_exe_is_there() {
    let dir = temp_dir("launcher");
    let record = dir.join("launcher.json");
    assert_eq!(launcher_exe_from(&record), None);
    let exe = dir.join("ironjaw-launcher.exe");
    std::fs::write(&record, json!({ "check_on_open": false, "exe": exe }).to_string()).unwrap();
    assert_eq!(launcher_exe_from(&record), None, "recorded, but the file is gone");
    std::fs::write(&exe, b"x").unwrap();
    assert_eq!(launcher_exe_from(&record), Some(exe));
    std::fs::write(&record, json!({ "check_on_open": true }).to_string()).unwrap();
    assert_eq!(launcher_exe_from(&record), None);
    std::fs::write(&record, json!({ "exe": "relative\\path.exe" }).to_string()).unwrap();
    assert_eq!(launcher_exe_from(&record), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_site_is_named_in_one_place() {
    assert_eq!(SITE, "https://topologyaudio.com");
    assert_eq!(DOWNLOAD_PAGE, "https://topologyaudio.com/download/");
    assert_eq!(site_host!(), "topologyaudio.com");
}

#[test]
fn product_ids_and_names() {
    for id in [PULSAR, KEYSLICE, COHORT, "a", "x.y_z-1", "0abc"] {
        assert!(valid_product_id(id), "{id}");
    }
    for id in ["", "Pulsar", "-x", ".x", "a b", "x".repeat(41).as_str(), "pulsär"] {
        assert!(!valid_product_id(id), "{id}");
    }
    assert_eq!(products::display_name(KEYSLICE), "KeySlice");
    assert_eq!(products::display_name("something-new"), "something-new");
}

#[test]
fn dates_read_like_dates() {
    assert_eq!(date_text(0), "1 January 1970");
    assert_eq!(date_text(951_782_400), "29 February 2000");
    assert_eq!(date_text(1_798_761_599), "31 December 2026");
    assert_eq!(date_text(1_798_761_600), "1 January 2027");
    assert_eq!(date_text(1_800_000_000), "15 January 2027");
}

/// The plugin side of the local end-to-end run (ironjaw-site `tests/license_e2e.mjs`): a licence
/// file written by a devtools launcher after signing in through the real licence function and a
/// stand-in Patreon. Skipped unless that script runs it with the file and the throwaway keys.
#[test]
#[ignore = "run by ironjaw-site tests/license_e2e.mjs"]
fn end_to_end_licence_file_unlocks_the_expected_products() {
    let path = std::env::var("IJ_E2E_LICENSE_FILE").expect("IJ_E2E_LICENSE_FILE");
    let keys = KeySet::from_json(&std::env::var("IJ_E2E_LICENSE_KEYS").expect("IJ_E2E_LICENSE_KEYS"));
    let expect: Vec<String> = std::env::var("IJ_E2E_EXPECT").expect("IJ_E2E_EXPECT").split(',').map(str::to_string).collect();
    let now = now();
    for product in [products::PULSAR, products::KEYSLICE, products::COHORT] {
        let status = load_from(Path::new(&path), &keys, now, product);
        if expect.iter().any(|p| p == product) {
            assert!(matches!(status, Status::Licensed { days_left: 34 | 35, .. }), "{product}: {status:?}");
        } else {
            assert_eq!(status, Status::NotIncluded, "{product}");
        }
    }
    // and the production keys of this build refuse it: it was signed with a throwaway key
    assert_eq!(load_from(Path::new(&path), production_keys(), now, products::PULSAR), Status::Invalid);
}
