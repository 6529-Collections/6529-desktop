// OWNER: signing
//
// Vectors:
// - testdata/validator-releases.json(.sig): the validator's list as 6529.io
//   served it on 2026-11-14 (sequence 1794567162), signed in KMS by
//   alias/6529-validator-releases. Its ECDSA signature verifies here with
//   the validator's domain and key: the port checks exactly what the
//   validator checks. It has no post-quantum co-signature, so `verify`
//   refuses it whole.
// - testdata/desktop-releases.json(.sig): a Desktop list signed with the
//   validator's own test secret ([0x65; 32], crates/releases' TEST_SECRET)
//   in Desktop's domain. Cross-checked once with the validator's
//   releases_feed.py (its pure-Python keccak, address and ECDSA check). A
//   list from before the co-signature: `verify` refuses it whole.
// - testdata/desktop-releases-dryrun.json(.sig): what Desktop's own signing
//   tool wrote in a dry run (`packaging/releases-feed.sh add <the signing
//   lane's rehearsal folder> 0.1.0 --dry-run`, 2026-11-14): the same test
//   secret, Desktop's domain, the tool's canonical bytes. Co-signed on
//   2026-12-07 by the tool's dry-run steps over the same bytes (`cosign-test`
//   with OpenSSL and the test key from seed [0x65; 32], then `digest`,
//   `sign-test` and `attach --test-key`): the member last, as a real list.
// - testdata/pq-cosign.json: the co-signature's vectors (pq.rs).
// - Everything else is made from the sample below, co-signed and signed
//   here (`cosigned`, `signed`) with the same test keys.

use super::check::{assess, decide, download_feed, Held, Verdict};
use super::feed::Feed;
use super::fetch::{
  check_fetched, check_fetched_with_log, envelope, held_error_line, held_path, load_held,
  open_envelope, read_held, read_limited, store, url_ok, Fetcher, MIXED_RETRIES,
};
use super::gate::{checked, Gate, MIN_INTERVAL};
use super::notice::{notice, AVAILABLE, ERROR, NOT_AVAILABLE};
use super::pq::{self, PqCheck, PqKey};
use super::sig::{address_of_sec1, keccak256, verify, verify_ecdsa};
use super::version::Version;
use super::{
  digest, hex, Error, Trust, DOMAIN, MAX_FEED_BYTES, RELEASE_KEY, RELEASE_KEY_ADDRESS,
  STALE_AFTER_SECS, TRUSTED_KEYS, TRUSTED_PQ_KEYS,
};
use k256::ecdsa::SigningKey;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const VALIDATOR_DOMAIN: &[u8] = b"6529 Validator releases v1";
/// The validator's release key (its `releases::RELEASES_KEY`).
const VALIDATOR_KEY: [u8; 65] = [
  0x04, 0x39, 0x82, 0x73, 0x93, 0xcf, 0x57, 0xca, 0x2b, 0x10, 0xd9, 0x4e, 0xbe, 0xa4, 0x8f, 0xcb,
  0x70, 0xfd, 0x9c, 0x30, 0x64, 0xc3, 0x69, 0x93, 0xa7, 0x5e, 0x69, 0xe7, 0x16, 0x9b, 0x79, 0x72,
  0x2f, 0x36, 0xe0, 0x5b, 0x73, 0x54, 0xa8, 0xc6, 0x88, 0x33, 0xa7, 0xfa, 0xa6, 0xe4, 0xba, 0xfe,
  0xbb, 0xad, 0xc1, 0x8a, 0x13, 0xc1, 0xae, 0x5a, 0xc7, 0xb8, 0x62, 0x95, 0x3e, 0xef, 0xd1, 0xb6,
  0x5f,
];
const VALIDATOR_LIST: &[u8] = include_bytes!("testdata/validator-releases.json");
const VALIDATOR_SIG: &[u8] = include_bytes!("testdata/validator-releases.json.sig");
const DESKTOP_LIST: &[u8] = include_bytes!("testdata/desktop-releases.json");
const DESKTOP_SIG: &[u8] = include_bytes!("testdata/desktop-releases.json.sig");
const DRYRUN_LIST: &[u8] = include_bytes!("testdata/desktop-releases-dryrun.json");
const DRYRUN_SIG: &[u8] = include_bytes!("testdata/desktop-releases-dryrun.json.sig");

/// The validator's test secret; never a real key.
const TEST_SECRET: [u8; 32] = [0x65; 32];
const OTHER_SECRET: [u8; 32] = [0x77; 32];
/// The co-signature's test key: ML-DSA-87 from this seed, the vectors' and
/// the release tool's dry-run key, which rehearsal builds trust
/// (`pq::REHEARSAL_PQ_KEY`); never 6529's.
const PQ_TEST_SEED: [u8; 32] = [0x65; 32];
/// The post-quantum keys of the tests' trust: the test key only.
const TEST_PQ_KEYS: &[PqKey<'static>] = &[pq::REHEARSAL_PQ];
/// 2026-11-14T12:00:00Z.
const NOW: u64 = 1_794_657_600;

fn public_key(secret: &[u8; 32]) -> [u8; 65] {
  let sk = SigningKey::from_slice(secret).unwrap();
  sk.verifying_key()
    .to_encoded_point(false)
    .as_bytes()
    .try_into()
    .unwrap()
}

/// A trust of `domain` and the ECDSA `keys` that takes the test key's
/// co-signature.
fn trust_of(domain: &'static [u8], keys: &[[u8; 65]]) -> Trust {
  Trust {
    domain,
    keys: Box::leak(keys.to_vec().into_boxed_slice()),
    pq_keys: TEST_PQ_KEYS,
  }
}

/// The TEST key's signature and the test key's co-signature, in Desktop's
/// domain: a rehearsal build's trust, without 6529's keys.
fn test_trust() -> Trust {
  trust_of(DOMAIN, &[public_key(&TEST_SECRET)])
}

/// The test key's ML-DSA-87 key pair (aws-lc-rs, from [`PQ_TEST_SEED`]).
fn pq_test_key() -> aws_lc_rs::signature::PqdsaKeyPair {
  use aws_lc_rs::signature::{PqdsaKeyPair, ML_DSA_87_SIGNING};
  PqdsaKeyPair::from_seed(&ML_DSA_87_SIGNING, &PQ_TEST_SEED).unwrap()
}

/// The test key's entry of the member over `body` (a list without one), as
/// the signing tool writes it: ML-DSA-87 of `pq::signed_message(body)`.
fn pq_entry(body: &[u8]) -> String {
  use base64::Engine as _;
  let mut sig = [0u8; pq::ML_DSA_87_SIGNATURE_BYTES];
  let n = pq_test_key()
    .sign(&pq::signed_message(body), &mut sig)
    .unwrap();
  assert_eq!(n, pq::ML_DSA_87_SIGNATURE_BYTES);
  format!(
    "{{\"algorithm\":\"{}\",\"key\":\"{}\",\"signature\":\"{}\"}}",
    pq::ML_DSA_87,
    pq::REHEARSAL_PQ_KEY_ID,
    base64::engine::general_purpose::STANDARD.encode(sig)
  )
}

/// `body` co-signed by the test key: the member put last.
fn cosigned(body: &[u8]) -> Vec<u8> {
  with_member(body, &pq_entry(body))
}

/// `json` signed with `secret` in `domain`, as KMS and the producer sign it.
fn sign_with(secret: &[u8; 32], domain: &[u8], json: &[u8]) -> Vec<u8> {
  let sk = SigningKey::from_slice(secret).unwrap();
  let (sig, _) = sk.sign_prehash_recoverable(&digest(domain, json)).unwrap();
  let sig = sig.normalize_s().unwrap_or(sig);
  let address = address_of_sec1(&public_key(secret)).unwrap();
  format!(
    "{{\"format\":1,\"algorithm\":\"ecdsa-secp256k1-sha256\",\"key\":\"{address}\",\"signature\":\"0x{}\"}}\n",
    hex(&sig.to_bytes())
  )
  .into_bytes()
}

/// Exercise the automatic installer's real cache checks with its own
/// disposable installer hashes and the signing tool's TEST keys.
#[cfg(not(feature = "rehearsal"))]
pub(super) fn installer_fixture(body: &[u8], dual: bool) -> (Trust, Vec<u8>, Vec<u8>) {
  let json = if dual { cosigned(body) } else { body.to_vec() };
  let sig = sign_with(&TEST_SECRET, DOMAIN, &json);
  (test_trust(), json, sig)
}

// Give both builds a visible release in each channel.
const SAMPLE_FIRST: &str = if super::REHEARSAL {
  "0.1.0-rehearsal.1"
} else {
  "0.1.0"
};
const SAMPLE_STABLE: &str = if super::REHEARSAL {
  "0.2.0-rehearsal.1"
} else {
  "0.2.0"
};
const SAMPLE_TEST: &str = if super::REHEARSAL {
  "0.3.0-rehearsal.1"
} else {
  "0.3.0-rc.1"
};

/// A Desktop list in the validator's canonical form.
fn sample(sequence: u64, published: &str) -> Vec<u8> {
  let file = |name: &str, c: char| {
    format!(
      "{{\"name\":\"{name}\",\"size\":1000,\"sha256\":\"{}\"}}",
      c.to_string().repeat(64)
    )
  };
  let release = |v: &str, channel: &str, id: char| {
    format!(
      "{{\"version\":\"{v}\",\"channel\":\"{channel}\",\"date\":\"2026-11-14\",\"commit\":\"{}\",\"software_id\":\"0x{}\",\"notes\":\"What changed in {v}.\",\"notes_url\":\"https://6529.io/desktop/releases#{v}\",\"files\":[{},{},{}]}}",
      "3".repeat(40),
      id.to_string().repeat(64),
      file(&format!("6529-Desktop_{v}_windows-x64-setup.exe"), 'a'),
      file(&format!("6529-Desktop_{v}_macos-arm64.dmg"), 'b'),
      file("release.json", 'c'),
    )
  };
  format!(
    "{{\"format\":1,\"sequence\":{sequence},\"published\":\"{published}\",\"download_page\":\"https://6529.io/desktop\",\"releases\":[{},{},{}]}}\n",
    release(SAMPLE_TEST, "test", 'd'),
    release(SAMPLE_STABLE, "stable", 'e'),
    release(SAMPLE_FIRST, "stable", 'f'),
  )
  .into_bytes()
}

/// The sample co-signed by the test key, then signed with the TEST key: a
/// list [`test_trust`] takes.
fn signed(sequence: u64, published: &str) -> (Vec<u8>, Vec<u8>) {
  let json = cosigned(&sample(sequence, published));
  let sig = sign_with(&TEST_SECRET, DOMAIN, &json);
  (json, sig)
}

#[test]
fn versions_order_as_the_validator_orders_them() {
  let v = |s| Version::parse(s).unwrap();
  assert!(v("0.1.0-rc.4") < v("0.1.0-rc.10"));
  assert!(v("0.1.0-rc.10") < v("0.1.0"));
  assert!(v("0.1.0") < v("0.1.1-rc.1"));
  assert!(v("0.1.1-rc.1") < v("0.1.1"));
  for bad in [
    "0.1",
    "01.0.0",
    "0.1.0+b",
    "0.1.0-",
    "0.1.0-rc..1",
    "0.1.0-01",
  ] {
    assert!(Version::parse(bad).is_err(), "{bad}");
  }
}

#[test]
fn the_validator_key_has_the_validators_address() {
  assert_eq!(
    address_of_sec1(&VALIDATOR_KEY).unwrap(),
    "0xf005F32cb7Ecf25566B8Cf6685394e0cC694B832"
  );
}

#[test]
fn the_validators_published_list_verifies_with_the_validators_domain_and_key() {
  let validator = trust_of(VALIDATOR_DOMAIN, &[VALIDATOR_KEY]);
  verify_ecdsa(VALIDATOR_LIST, VALIDATOR_SIG, &validator).unwrap();
  let feed = Feed::parse(VALIDATOR_LIST).unwrap();
  assert_eq!(feed.sequence, 1_794_567_162);
  assert!(!feed.releases.is_empty());
  // Signed before the co-signature existed: refused whole.
  assert_eq!(
    verify(VALIDATOR_LIST, VALIDATOR_SIG, &validator).unwrap_err(),
    Error::PqAbsent
  );
  // The same bytes and key in Desktop's domain: a validator list never
  // passes for a Desktop list.
  let desktop_domain = trust_of(DOMAIN, &[VALIDATOR_KEY]);
  assert_eq!(
    verify(VALIDATOR_LIST, VALIDATOR_SIG, &desktop_domain).unwrap_err(),
    Error::BadSignature
  );
  // Desktop's own trust does not know the validator's key.
  assert!(matches!(
    verify(VALIDATOR_LIST, VALIDATOR_SIG, &Trust::desktop()),
    Err(Error::UnknownKey(_))
  ));
}

#[test]
fn the_desktop_vector_verifies_with_its_key_only_in_desktops_domain() {
  verify_ecdsa(DESKTOP_LIST, DESKTOP_SIG, &test_trust()).unwrap();
  let feed = Feed::parse(DESKTOP_LIST).unwrap();
  assert_eq!(feed.sequence, 1_794_657_600);
  assert_eq!(feed.releases[0].version, "0.3.0-rc.1");
  // A list from before the co-signature: refused whole.
  assert_eq!(
    verify(DESKTOP_LIST, DESKTOP_SIG, &test_trust()).unwrap_err(),
    Error::PqAbsent
  );
  let wrong_domain = trust_of(VALIDATOR_DOMAIN, &[public_key(&TEST_SECRET)]);
  assert_eq!(
    verify(DESKTOP_LIST, DESKTOP_SIG, &wrong_domain).unwrap_err(),
    Error::BadSignature
  );
}

#[test]
fn a_tampered_list_or_signature_is_refused() {
  let (json, sig) = signed(5, "2026-11-14T12:00:00Z");
  let t = test_trust();
  assert!(verify(&json, &sig, &t).is_ok());
  // One byte of the list: still valid JSON, still a valid list.
  let tampered = String::from_utf8(json.clone())
    .unwrap()
    .replace("\"sequence\":5", "\"sequence\":9");
  assert_eq!(
    verify(tampered.as_bytes(), &sig, &t).unwrap_err(),
    Error::BadSignature
  );
  // A space: the bytes are signed, not the meaning.
  let mut spaced = json.clone();
  spaced.insert(1, b' ');
  assert_eq!(verify(&spaced, &sig, &t).unwrap_err(), Error::BadSignature);
  // The signature's last digit.
  let mut s = String::from_utf8(sig.clone()).unwrap();
  let at = s.rfind('"').unwrap() - 1;
  let last = if &s[at..=at] == "0" { "1" } else { "0" };
  s.replace_range(at..=at, last);
  assert_eq!(
    verify(&json, s.as_bytes(), &t).unwrap_err(),
    Error::BadSignature
  );
}

#[test]
fn a_list_signed_by_another_key_is_refused() {
  let json = cosigned(&sample(5, "2026-11-14T12:00:00Z"));
  let t = test_trust();
  // Signed by a key this build does not trust, naming itself.
  let other = sign_with(&OTHER_SECRET, DOMAIN, &json);
  assert!(matches!(
    verify(&json, &other, &t),
    Err(Error::UnknownKey(_))
  ));
  // Signed by another key, naming the trusted one.
  let lie = String::from_utf8(other).unwrap().replace(
    &address_of_sec1(&public_key(&OTHER_SECRET)).unwrap(),
    &address_of_sec1(&public_key(&TEST_SECRET)).unwrap(),
  );
  assert_eq!(
    verify(&json, lie.as_bytes(), &t).unwrap_err(),
    Error::BadSignature
  );
  // The key's address matches in any case.
  let ours = String::from_utf8(sign_with(&TEST_SECRET, DOMAIN, &json)).unwrap();
  let lower = ours.replace(
    &address_of_sec1(&public_key(&TEST_SECRET)).unwrap(),
    &address_of_sec1(&public_key(&TEST_SECRET))
      .unwrap()
      .to_ascii_lowercase(),
  );
  assert!(verify(&json, lower.as_bytes(), &t).is_ok());
}

#[test]
fn malformed_lists_and_signature_files_are_refused() {
  let t = test_trust();
  // A list cut short can't carry its co-signature at its end: refused for
  // that, before anything of it is parsed.
  let garbage = b"{\"format\":1,\"sequence\":".to_vec();
  let sig = sign_with(&TEST_SECRET, DOMAIN, &garbage);
  assert_eq!(verify(&garbage, &sig, &t).unwrap_err(), Error::PqAbsent);
  // Co-signed and signed, but not JSON.
  let garbage = cosigned(b"{\"format\":1,\"sequence\":}\n");
  let sig = sign_with(&TEST_SECRET, DOMAIN, &garbage);
  assert!(matches!(
    verify(&garbage, &sig, &t),
    Err(Error::Malformed(_))
  ));
  let later = cosigned(b"{\"format\":2}\n");
  let sig = sign_with(&TEST_SECRET, DOMAIN, &later);
  assert_eq!(verify(&later, &sig, &t).unwrap_err(), Error::Format(2));
  // Signed, but breaking a rule: oldest first.
  let disordered = String::from_utf8(sample(5, "2026-11-14T12:00:00Z"))
    .unwrap()
    .replace(
      &format!("\"version\":\"{SAMPLE_FIRST}\""),
      "\"version\":\"0.9.0\"",
    );
  let disordered = cosigned(disordered.as_bytes());
  let sig = sign_with(&TEST_SECRET, DOMAIN, &disordered);
  assert!(matches!(
    verify(&disordered, &sig, &t),
    Err(Error::Invalid(_))
  ));
  // Signed, but a file listed with no bytes (6529bot review of PR #2: the
  // download's progress is a share of the listed size).
  let empty = String::from_utf8(sample(5, "2026-11-14T12:00:00Z"))
    .unwrap()
    .replacen("\"size\":1000", "\"size\":0", 1);
  let empty = cosigned(empty.as_bytes());
  let sig = sign_with(&TEST_SECRET, DOMAIN, &empty);
  assert!(matches!(
    verify(&empty, &sig, &t),
    Err(Error::Invalid(m)) if m.contains("size is 0")
  ));
  // The signature file: not JSON, another algorithm, a short signature.
  let json = sample(5, "2026-11-14T12:00:00Z");
  assert!(matches!(verify(&json, b"{}", &t), Err(Error::Malformed(_))));
  let good = String::from_utf8(sign_with(&TEST_SECRET, DOMAIN, &json)).unwrap();
  let alg = good.replace("ecdsa-secp256k1-sha256", "ed25519");
  assert!(matches!(
    verify(&json, alg.as_bytes(), &t),
    Err(Error::Malformed(_))
  ));
  let short = good.replace("\"signature\":\"0x", "\"signature\":\"0x00");
  assert!(matches!(
    verify(&json, short.as_bytes(), &t),
    Err(Error::Malformed(_))
  ));
}

#[test]
fn oversized_lists_and_answers_are_refused() {
  let t = test_trust();
  let big = vec![b' '; MAX_FEED_BYTES + 1];
  let sig = sign_with(&TEST_SECRET, DOMAIN, &big);
  assert_eq!(
    verify(&big, &sig, &t).unwrap_err(),
    Error::TooLarge("releases.json")
  );
  let json = sample(5, "2026-11-14T12:00:00Z");
  assert_eq!(
    verify(&json, &vec![b' '; 1025], &t).unwrap_err(),
    Error::TooLarge("releases.json.sig")
  );
  // The download: more than the limit is an error, never a truncated list.
  let answer = vec![b'x'; MAX_FEED_BYTES + 1];
  assert_eq!(
    read_limited(&answer[..], MAX_FEED_BYTES, "releases.json").unwrap_err(),
    Error::TooLarge("releases.json")
  );
  assert_eq!(
    read_limited(&answer[..MAX_FEED_BYTES], MAX_FEED_BYTES, "releases.json")
      .unwrap()
      .len(),
    MAX_FEED_BYTES
  );
}

#[test]
fn a_newer_release_on_this_channel_is_announced() {
  let feed = Feed::parse(&sample(5, "2026-11-14T12:00:00Z")).unwrap();
  match assess(&feed, SAMPLE_FIRST, "stable", NOW).unwrap() {
    Verdict::Available {
      release,
      download_page,
      ..
    } => {
      // The test release above it is not offered to a stable build.
      assert_eq!(release.version, SAMPLE_STABLE);
      assert_eq!(download_page, "https://6529.io/desktop");
    }
    v => panic!("{v:?}"),
  }
  match assess(&feed, SAMPLE_FIRST, "test", NOW).unwrap() {
    Verdict::Available { release, .. } => assert_eq!(release.version, SAMPLE_TEST),
    v => panic!("{v:?}"),
  }
  assert_eq!(
    assess(&feed, SAMPLE_STABLE, "stable", NOW).unwrap(),
    Verdict::Current {
      version: SAMPLE_STABLE.into(),
      sequence: 5
    }
  );
  // A development build cannot infer its status from a list that omits it.
  assert!(matches!(
    assess(&feed, "9.0.0", "test", NOW),
    Err(Error::Invalid(_))
  ));
}

#[test]
fn a_rolled_back_list_is_refused_and_the_floor_kept() {
  let t = test_trust();
  let (j2, s2) = signed(20, "2026-11-14T12:00:00Z");
  let held = Held::verify(&j2, &s2, &t).unwrap();
  let (j1, s1) = signed(10, "2026-11-14T11:00:00Z");
  let o = decide(Some(&held), (&j1, &s1), &t, SAMPLE_FIRST, "stable", NOW);
  assert_eq!(o.verdict.unwrap_err(), Error::RolledBack(20, 10));
  assert!(o.keep.is_none());
  // The same list again: an answer, nothing new to keep.
  let o = decide(Some(&held), (&j2, &s2), &t, SAMPLE_FIRST, "stable", NOW);
  assert!(matches!(o.verdict, Ok(Verdict::Available { .. })));
  assert!(o.keep.is_none());
  // A newer list replaces it.
  let (j3, s3) = signed(30, "2026-11-14T12:30:00Z");
  let o = decide(Some(&held), (&j3, &s3), &t, SAMPLE_FIRST, "stable", NOW);
  assert_eq!(o.keep.unwrap().feed.sequence, 30);
  // A list this build cannot verify neither answers nor replaces.
  let other = sign_with(&OTHER_SECRET, DOMAIN, &j3);
  let o = decide(Some(&held), (&j3, &other), &t, SAMPLE_FIRST, "stable", NOW);
  assert!(matches!(o.verdict, Err(Error::UnknownKey(_))));
  assert!(o.keep.is_none());
}

#[test]
fn a_stale_list_never_says_up_to_date() {
  let t = test_trust();
  // Signed 2026-08-01: more than 90 days before NOW.
  let (json, sig) = signed(5, "2026-08-01T00:00:00Z");
  let o = decide(None, (&json, &sig), &t, SAMPLE_STABLE, "stable", NOW);
  assert_eq!(
    o.verdict.unwrap_err(),
    Error::Stale("2026-08-01T00:00:00Z".into())
  );
  // It raises the floor but cannot recommend a release.
  assert!(o.keep.is_some());
  let o = decide(None, (&json, &sig), &t, SAMPLE_FIRST, "stable", NOW);
  assert!(matches!(o.verdict, Err(Error::Stale(_))));
  // Just inside the window: current.
  let published = NOW - STALE_AFTER_SECS + 60;
  assert!(published > super::time::parse_utc("2026-08-01T00:00:00Z").unwrap());
  let (json, sig) = signed(6, "2026-08-16T12:01:00Z");
  let o = decide(None, (&json, &sig), &t, SAMPLE_STABLE, "stable", NOW);
  assert!(
    matches!(o.verdict, Ok(Verdict::Current { .. })),
    "{:?}",
    o.verdict
  );
}

#[test]
fn the_held_list_survives_on_disk_and_a_damaged_one_holds_nothing() {
  let t = test_trust();
  let dir = std::env::temp_dir().join(format!("desktop-updates-test-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  assert!(load_held(&dir, &t).is_none());
  let (json, sig) = signed(7, "2026-11-14T12:00:00Z");
  let held = Held::verify(&json, &sig, &t).unwrap();
  store(&dir, &held).unwrap();
  assert_eq!(load_held(&dir, &t).unwrap().feed.sequence, 7);
  let env = envelope(&json, &sig);
  assert_eq!(open_envelope(&env), Some((&json[..], &sig[..])));
  // Another key's view of the same file: nothing held.
  assert!(load_held(&dir, &trust_of(DOMAIN, &[public_key(&OTHER_SECRET)])).is_none());
  // A damaged file: nothing held.
  let path = super::fetch::held_path(&dir);
  let mut bytes = std::fs::read(&path).unwrap();
  let n = bytes.len();
  bytes[n - 10] ^= 1;
  std::fs::write(&path, &bytes).unwrap();
  assert!(load_held(&dir, &t).is_none());
  assert!(open_envelope(b"6529RLS1\0\0").is_none());
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn only_https_addresses_are_fetched() {
  assert!(url_ok("https://6529.io/desktop/releases.json"));
  assert!(!url_ok("http://6529.io/desktop/releases.json"));
  assert!(!url_ok("https:///releases.json"));
  assert!(!url_ok("file:///releases.json"));
  assert!(url_ok(super::DEFAULT_URL));
}

// ---- Desktop's release key ----

/// The public key of KMS `alias/6529-desktop-releases`, as `aws kms
/// get-public-key` returned it on 2026-11-14 (the last 65 bytes of its
/// SubjectPublicKeyInfo).
const RELEASE_KEY_HEX: &str = "04ce7d543fd0fc2711b58d2a43984977e08493da4cb3ab6cd73290ae6d3917bebb02182f0c54c07a985ff0e7463fb92e9fd339963e95c94d5ac1f278dfc85a2992";

#[test]
fn desktops_trusted_key_is_the_kms_release_key() {
  #[cfg(not(feature = "rehearsal"))]
  assert_eq!(TRUSTED_KEYS, &[RELEASE_KEY]);
  #[cfg(feature = "rehearsal")]
  assert_eq!(TRUSTED_KEYS, &[RELEASE_KEY, super::REHEARSAL_KEY]);
  assert_eq!(hex(&RELEASE_KEY), RELEASE_KEY_HEX);
  // A point on secp256k1, with the address its signature files name.
  let vk = k256::ecdsa::VerifyingKey::from_sec1_bytes(&RELEASE_KEY).unwrap();
  assert_eq!(
    address_of_sec1(&RELEASE_KEY).as_deref(),
    Some(RELEASE_KEY_ADDRESS)
  );
  let compressed = hex(vk.to_encoded_point(true).as_bytes());
  // The same key where people and the signing tool read it.
  let docs = include_str!("../../../docs/updates.md");
  for fact in [RELEASE_KEY_HEX, compressed.as_str(), RELEASE_KEY_ADDRESS] {
    assert!(docs.contains(fact), "docs/updates.md lacks {fact}");
  }
  let tool = include_str!("../../../packaging/signing/releases_feed.py");
  let key_hex: String = tool
    .split("KEY_HEX = (")
    .nth(1)
    .and_then(|r| r.split(')').next())
    .unwrap()
    .split('"')
    .skip(1)
    .step_by(2)
    .collect();
  assert_eq!(key_hex, RELEASE_KEY_HEX);
  assert!(tool.contains(&format!("KEY_ADDRESS = \"{RELEASE_KEY_ADDRESS}\"")));
}

#[test]
fn only_a_rehearsal_build_trusts_the_test_key_and_it_still_requires_both_signatures() {
  let (json, sig) = signed(5, "2026-11-14T12:00:00Z");
  assert!(verify(&json, &sig, &test_trust()).is_ok());
  let dual = verify(&json, &sig, &Trust::desktop());
  let legacy = verify(DESKTOP_LIST, DESKTOP_SIG, &Trust::desktop());
  if super::REHEARSAL {
    assert_eq!(dual.unwrap().sequence, 5);
    assert_eq!(legacy.unwrap_err(), Error::PqAbsent);
  } else {
    assert!(matches!(dual, Err(Error::UnknownKey(_))));
    assert!(matches!(legacy, Err(Error::UnknownKey(_))));
  }
}

#[test]
fn the_validators_key_and_domain_never_pass_for_desktop() {
  let desktop = Trust::desktop();
  assert_ne!(desktop.domain, VALIDATOR_DOMAIN);
  assert!(!desktop.keys.contains(&VALIDATOR_KEY));
  assert!(matches!(
    verify(VALIDATOR_LIST, VALIDATOR_SIG, &desktop),
    Err(Error::UnknownKey(_))
  ));
  // Even a build that trusted the validator's key beside Desktop's would
  // refuse the validator's list: it is signed in the validator's domain.
  let both = trust_of(DOMAIN, &[RELEASE_KEY, VALIDATOR_KEY]);
  assert_eq!(
    verify(VALIDATOR_LIST, VALIDATOR_SIG, &both).unwrap_err(),
    Error::BadSignature
  );
}

#[test]
fn the_signing_tools_dry_run_verifies_under_the_test_key_only() {
  let feed = verify(DRYRUN_LIST, DRYRUN_SIG, &test_trust()).unwrap();
  assert_eq!(feed.releases.len(), 1);
  assert_eq!(feed.releases[0].version, "0.1.0");
  assert_eq!(feed.download_page(), "https://6529.io/desktop");
  assert!(feed.releases[0]
    .files
    .iter()
    .any(|f| f.name == "release.json"));
  let desktop = verify(DRYRUN_LIST, DRYRUN_SIG, &Trust::desktop());
  if super::REHEARSAL {
    assert_eq!(desktop.unwrap(), feed);
  } else {
    assert!(matches!(desktop, Err(Error::UnknownKey(_))));
  }
  // The tool's co-signature (OpenSSL, over mu, as KMS signs) is the test
  // key's, read and verified here by aws-lc-rs; 6529's keys don't know it.
  assert_eq!(
    pq::check(DRYRUN_LIST, TEST_PQ_KEYS),
    PqCheck::Verified(vec![pq::REHEARSAL_PQ_KEY_ID.to_string()])
  );
  assert_eq!(pq::check(DRYRUN_LIST, pq::PQ_KEYS), PqCheck::Unknown);
  // A verified list still cannot offer a download to an unlisted build.
  let t = test_trust();
  let o = decide(None, (DRYRUN_LIST, DRYRUN_SIG), &t, "0.0.9", "test", NOW);
  assert!(matches!(o.verdict, Err(Error::Invalid(_))));
  let o = decide(None, (DRYRUN_LIST, DRYRUN_SIG), &t, "0.1.0", "test", NOW);
  if super::REHEARSAL {
    assert!(matches!(o.verdict, Err(Error::Invalid(_))));
  } else {
    assert!(matches!(o.verdict, Ok(Verdict::Current { .. })));
  }
}

// ---- What the page hears ----

#[test]
fn a_newer_release_is_reported_with_where_to_get_it_and_nothing_to_download() {
  let t = test_trust();
  let (json, sig) = signed(5, "2026-11-14T12:00:00Z");
  let n = notice(&decide(None, (&json, &sig), &t, SAMPLE_FIRST, "stable", NOW).verdict);
  assert_eq!(n.event, AVAILABLE);
  assert_eq!(n.payload["version"], SAMPLE_STABLE);
  assert_eq!(
    n.payload["releaseName"],
    format!("6529 Desktop {SAMPLE_STABLE}")
  );
  assert_eq!(n.payload["downloadPage"], "https://6529.io/desktop");
  assert_eq!(
    n.payload["notesUrl"],
    format!("https://6529.io/desktop/releases#{SAMPLE_STABLE}")
  );
  assert_eq!(n.payload["urgent"], false);
  assert_eq!(n.payload["files"], serde_json::json!([]));
  let n = notice(&decide(None, (&json, &sig), &t, SAMPLE_STABLE, "stable", NOW).verdict);
  assert_eq!(n.event, NOT_AVAILABLE);
  assert_eq!(n.payload["version"], SAMPLE_STABLE);
  // Refused and stale lists: an error the page can tell apart.
  let other = sign_with(&OTHER_SECRET, DOMAIN, &json);
  let n = notice(&decide(None, (&json, &other), &t, SAMPLE_FIRST, "stable", NOW).verdict);
  assert_eq!(
    (n.event, n.payload["kind"].as_str()),
    (ERROR, Some("refused"))
  );
  let (old, old_sig) = signed(6, "2026-08-01T00:00:00Z");
  let n = notice(&decide(None, (&old, &old_sig), &t, SAMPLE_STABLE, "stable", NOW).verdict);
  assert_eq!(
    (n.event, n.payload["kind"].as_str()),
    (ERROR, Some("stale"))
  );
}

// ---- A missing or silent list (none is published yet) ----

const NOT_FOUND: &str = "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot found";

/// One request a test server saw.
#[derive(Clone, Debug)]
struct Req {
  /// The path without the query.
  path: String,
  /// The query, without `?` (empty when none).
  query: String,
  /// It carried `Cache-Control: no-cache`.
  no_cache: bool,
}

type Log = Arc<Mutex<Vec<Req>>>;

/// A local HTTP server: `answer(request)` is the whole response. Logs every
/// request (one per connection: every response closes it).
fn serve(answer: impl Fn(&Req) -> Vec<u8> + Send + 'static) -> (String, Log) {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let url = format!(
    "http://{}/desktop/releases.json",
    listener.local_addr().unwrap()
  );
  let log: Log = Arc::new(Mutex::new(Vec::new()));
  let seen = log.clone();
  std::thread::spawn(move || {
    for stream in listener.incoming() {
      let Ok(mut stream) = stream else { continue };
      let mut buf = [0u8; 8192];
      let n = stream.read(&mut buf).unwrap_or(0);
      let head = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
      let target = head.split(' ').nth(1).unwrap_or("/").to_string();
      let (path, query) = target.split_once('?').unwrap_or((&target, ""));
      let req = Req {
        path: path.to_string(),
        query: query.to_string(),
        no_cache: head
          .lines()
          .any(|l| l.trim_end() == "cache-control: no-cache"),
      };
      seen.lock().unwrap().push(req.clone());
      let _ = stream.write_all(&answer(&req));
    }
  });
  (url, log)
}

/// A 200 answer naming `pair` in `X-Release-List-Pair`, if any.
fn pair_response(body: &[u8], pair: Option<&str>) -> Vec<u8> {
  let header = pair
    .map(|p| format!("X-Release-List-Pair: {p}\r\n"))
    .unwrap_or_default();
  let mut r = format!(
    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n{header}Connection: close\r\n\r\n",
    body.len()
  )
  .into_bytes();
  r.extend_from_slice(body);
  r
}

/// A server that accepts connections and never answers.
fn silent() -> String {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let url = format!(
    "http://{}/desktop/releases.json",
    listener.local_addr().unwrap()
  );
  std::thread::spawn(move || {
    let mut held = Vec::new();
    for stream in listener.incoming() {
      held.push(stream);
    }
  });
  url
}

fn ok_response(body: &[u8]) -> Vec<u8> {
  let mut r = format!(
    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
    body.len()
  )
  .into_bytes();
  r.extend_from_slice(body);
  r
}

/// Plain HTTP to 127.0.0.1; the app's own fetcher is https-only (checked
/// below).
const LOCAL: Fetcher = Fetcher {
  https_only: false,
  timeout: Duration::from_secs(5),
};

fn temp_dir(name: &str) -> std::path::PathBuf {
  let dir = std::env::temp_dir().join(format!("desktop-updates-{name}-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  dir
}

#[cfg(not(feature = "rehearsal"))]
#[test]
fn the_apps_fetcher_is_https_only_with_a_bounded_deadline() {
  const { assert!(Fetcher::RELEASE.https_only) };
  assert_eq!(Fetcher::RELEASE.timeout, Duration::from_secs(20));
  assert!(matches!(
    Fetcher::RELEASE.fetch("http://127.0.0.1:9/desktop/releases.json"),
    Err(Error::Unavailable(_))
  ));
}

#[test]
fn a_missing_list_is_a_quiet_could_not_check_and_keeps_the_floor() {
  let (url, hits) = serve(|_| NOT_FOUND.as_bytes().to_vec());
  let fetched = LOCAL.fetch(&url);
  assert_eq!(
    fetched.clone().unwrap_err(),
    Error::Unavailable("releases.json: HTTP 404".into())
  );
  // One request: no retry, and the signature is never asked for.
  assert_eq!(hits.lock().unwrap().len(), 1);
  // The list already held stays, and nothing says "up to date".
  let t = test_trust();
  let dir = temp_dir("missing");
  let (json, sig) = signed(5, "2026-11-14T12:00:00Z");
  store(&dir, &Held::verify(&json, &sig, &t).unwrap()).unwrap();
  let answer = check_fetched(&dir, fetched, &t, SAMPLE_FIRST, "stable", NOW);
  assert!(matches!(answer, Err(Error::Unavailable(_))));
  assert_eq!(load_held(&dir, &t).unwrap().feed.sequence, 5);
  let n = notice(&answer);
  assert_eq!(n.event, ERROR);
  assert_eq!(n.payload["kind"], "unavailable");
  assert_eq!(
    n.payload["message"],
    "couldn't check for updates: releases.json: HTTP 404"
  );
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_silent_server_is_given_up_on_at_the_deadline() {
  let url = silent();
  let quick = Fetcher {
    https_only: false,
    timeout: Duration::from_secs(1),
  };
  let started = Instant::now();
  assert_eq!(
    quick.fetch(&url).unwrap_err(),
    Error::Unavailable("releases.json: timed out".into())
  );
  assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn a_published_list_is_fetched_verified_and_kept() {
  let (json, sig) = signed(5, "2026-11-14T12:00:00Z");
  let (url, hits) = serve(move |req| {
    if req.path.ends_with(".sig") {
      ok_response(&sig)
    } else {
      ok_response(&json)
    }
  });
  let t = test_trust();
  let dir = temp_dir("published");
  let answer = check_fetched(&dir, LOCAL.fetch(&url), &t, SAMPLE_FIRST, "stable", NOW);
  assert!(matches!(answer, Ok(Verdict::Available { .. })));
  assert_eq!(hits.lock().unwrap().len(), 2);
  assert_eq!(load_held(&dir, &t).unwrap().feed.sequence, 5);
  // Desktop's own trust accepts this pair only in a rehearsal.
  let other = temp_dir("published-desktop");
  let desktop = Trust::desktop();
  let answer = check_fetched(
    &other,
    LOCAL.fetch(&url),
    &desktop,
    SAMPLE_FIRST,
    "stable",
    NOW,
  );
  if super::REHEARSAL {
    assert!(matches!(answer, Ok(Verdict::Available { .. })));
    assert_eq!(load_held(&other, &desktop).unwrap().feed.sequence, 5);
  } else {
    assert!(matches!(answer, Err(Error::UnknownKey(_))));
    assert!(load_held(&other, &desktop).is_none());
  }
  let _ = std::fs::remove_dir_all(&dir);
  let _ = std::fs::remove_dir_all(&other);
}

#[test]
fn requests_share_one_fetch_per_interval_even_at_once() {
  let (url, hits) = serve(|_| NOT_FOUND.as_bytes().to_vec());
  let dir = temp_dir("gate");
  let t = test_trust();
  let gate = Mutex::new(Gate::new());
  let start = Instant::now();
  let clock = Mutex::new(start);
  let now = || *clock.lock().unwrap();
  let check = |previous: Option<&Verdict>| {
    assert!(previous.is_none());
    check_fetched(&dir, LOCAL.fetch(&url), &t, SAMPLE_FIRST, "stable", NOW)
  };
  // Eight requests at once, then a reload loop: one fetch.
  std::thread::scope(|s| {
    for _ in 0..8 {
      s.spawn(|| {
        let a = checked(&gate, now, check);
        assert!(matches!(a, Err(Error::Unavailable(_))));
      });
    }
  });
  for _ in 0..20 {
    assert!(matches!(
      checked(&gate, now, check),
      Err(Error::Unavailable(_))
    ));
  }
  assert_eq!(hits.lock().unwrap().len(), 1);
  // Just before the interval ends: still the same answer.
  *clock.lock().unwrap() = start + MIN_INTERVAL - Duration::from_secs(1);
  let _ = checked(&gate, now, check);
  assert_eq!(hits.lock().unwrap().len(), 1);
  // After it: one more fetch.
  *clock.lock().unwrap() = start + MIN_INTERVAL + Duration::from_secs(1);
  let _ = checked(&gate, now, check);
  assert_eq!(hits.lock().unwrap().len(), 2);
  let _ = std::fs::remove_dir_all(&dir);
}

fn gated_offer(
  dir: &std::path::Path,
  gate: &Mutex<Gate>,
  at: Instant,
  now: u64,
) -> Result<Verdict, Error> {
  let t = test_trust();
  checked(
    gate,
    || at,
    |previous| {
      if let Some(previous) = previous {
        return super::fetch::check_saved(dir, &t, SAMPLE_FIRST, "stable", now, previous);
      }
      let pair = signed(5, "2026-11-14T12:00:00Z");
      check_fetched(dir, Ok(pair), &t, SAMPLE_FIRST, "stable", now)
    },
  )
}

#[test]
fn cached_offer_expires_even_within_the_fetch_interval() {
  let dir = temp_dir("gate-expiry");
  let gate = Mutex::new(Gate::new());
  let t = Instant::now();
  let end = NOW + 30 * 86_400;
  assert!(matches!(
    gated_offer(&dir, &gate, t, end),
    Ok(Verdict::Available { .. })
  ));
  let answer = gated_offer(&dir, &gate, t + Duration::from_secs(1), end + 1);
  assert!(matches!(answer, Err(Error::Stale(_))), "{answer:?}");
  assert_eq!(notice(&answer).event, ERROR);
  let _ = std::fs::remove_dir_all(dir);
}

fn save_offer_list(dir: &std::path::Path, body: &str) {
  let json = cosigned(body.as_bytes());
  let sig = sign_with(&TEST_SECRET, DOMAIN, &json);
  let other = Held::verify(&json, &sig, &test_trust()).unwrap();
  store(dir, &other).unwrap();
}

#[test]
fn concurrent_checks_reuse_one_successful_fetch() {
  let dir = temp_dir("gate-shared");
  let gate = Mutex::new(Gate::new());
  let t = Instant::now();
  let trust = test_trust();
  let fetches = Mutex::new(0);
  let check = |previous: Option<&Verdict>| {
    if let Some(previous) = previous {
      return super::fetch::check_saved(&dir, &trust, SAMPLE_FIRST, "stable", NOW, previous);
    }
    *fetches.lock().unwrap() += 1;
    let pair = signed(5, "2026-11-14T12:00:00Z");
    check_fetched(&dir, Ok(pair), &trust, SAMPLE_FIRST, "stable", NOW)
  };
  std::thread::scope(|s| {
    for _ in 0..8 {
      s.spawn(|| {
        let answer = checked(&gate, || t, check);
        assert!(matches!(answer, Ok(Verdict::Available { sequence: 5, .. })));
      });
    }
  });
  assert_eq!(*fetches.lock().unwrap(), 1);
  let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn cached_offer_refuses_a_changed_offer_with_the_same_sequence() {
  let dir = temp_dir("gate-same");
  let gate = Mutex::new(Gate::new());
  let t = Instant::now();
  assert!(matches!(
    gated_offer(&dir, &gate, t, NOW),
    Ok(Verdict::Available { .. })
  ));
  let body = String::from_utf8(sample(5, "2026-11-14T12:00:00Z"))
    .unwrap()
    .replace("What changed", "Different release notes");
  save_offer_list(&dir, &body);
  let answer = gated_offer(&dir, &gate, t + Duration::from_secs(1), NOW + 1);
  assert!(matches!(answer, Err(Error::SameSequence)), "{answer:?}");
  let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn cached_offer_respects_a_newer_list_saved_by_another_copy() {
  let dir = temp_dir("gate-new-list");
  let gate = Mutex::new(Gate::new());
  let t = Instant::now();
  assert!(matches!(
    gated_offer(&dir, &gate, t, NOW),
    Ok(Verdict::Available { .. })
  ));
  let body = String::from_utf8(sample(6, "2026-11-14T12:00:00Z")).unwrap().replace(
    r#""releases":"#,
    &format!(r#""unsafe_versions":[{{"version":"{SAMPLE_STABLE}","reason":"Use the fixed release."}}],"releases":"#),
  );
  save_offer_list(&dir, &body);
  let answer = gated_offer(&dir, &gate, t + Duration::from_secs(1), NOW + 1);
  assert!(
    matches!(answer, Err(Error::Invalid(ref why)) if why.contains("unsafe")),
    "{answer:?}"
  );
  assert_eq!(notice(&answer).event, ERROR);
  let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn cached_offer_cannot_lower_the_floor_or_extend_the_interval() {
  let dir = temp_dir("gate-floor");
  let gate = Mutex::new(Gate::new());
  let t = Instant::now();
  let query = |s| gated_offer(&dir, &gate, t + Duration::from_secs(s), NOW + s);
  let put = |n| {
    let (json, sig) = signed(n, "2026-11-14T12:00:00Z");
    store(&dir, &Held::verify(&json, &sig, &test_trust()).unwrap()).unwrap();
  };
  assert!(matches!(
    query(0),
    Ok(Verdict::Available { sequence: 5, .. })
  ));
  put(7);
  assert!(matches!(
    query(1),
    Ok(Verdict::Available { sequence: 7, .. })
  ));
  put(6);
  let answer = query(2);
  assert!(matches!(answer, Err(Error::Storage(_))));
  assert!(download_feed(&answer, load_held(&dir, &test_trust()).map(|h| h.feed)).is_none());
  assert!(matches!(
    query(MIN_INTERVAL.as_secs()),
    Err(Error::RolledBack(6, 5))
  ));
  let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn cached_offer_needs_a_readable_verified_list() {
  let dir = temp_dir("gate-damage");
  let t = Instant::now();
  for missing in [true, false] {
    let gate = Mutex::new(Gate::new());
    assert!(matches!(
      gated_offer(&dir, &gate, t, NOW),
      Ok(Verdict::Available { .. })
    ));
    if missing {
      std::fs::remove_file(held_path(&dir)).unwrap();
    } else {
      std::fs::write(held_path(&dir), b"broken").unwrap();
    }
    assert_eq!(notice(&gated_offer(&dir, &gate, t, NOW)).event, ERROR);
  }
  let _ = std::fs::remove_dir_all(dir);
}

// ---- A mixed pair (a publish spreading through the site's caches) ----

/// Serves `json` and `sig`, naming `pairs(n)` = (list's, signature's) pair
/// headers for the n-th fetch of the two (0, 1, 2, ...).
fn serve_pairs(
  json: Vec<u8>,
  sig: Vec<u8>,
  pairs: impl Fn(usize) -> (Option<&'static str>, Option<&'static str>) + Send + 'static,
) -> (String, Log) {
  let fetches = AtomicUsize::new(0);
  serve(move |req| {
    if req.path.ends_with(".sig") {
      let n = fetches.fetch_add(1, Ordering::SeqCst);
      pair_response(&sig, pairs(n).1)
    } else {
      pair_response(&json, pairs(fetches.load(Ordering::SeqCst)).0)
    }
  })
}

fn assert_plain(r: &Req) {
  assert!(r.query.is_empty() && !r.no_cache, "{r:?}");
}

/// Both parts of a retry: no-cache, the same fresh query string.
fn assert_fresh_pair(list: &Req, sig: &Req) {
  assert!(list.no_cache && sig.no_cache, "{list:?} {sig:?}");
  assert!(list.query.starts_with("pair=") && list.query.len() > 5);
  assert_eq!(list.query, sig.query);
  assert!(list.path.ends_with("releases.json") && sig.path.ends_with("releases.json.sig"));
}

#[test]
fn a_matching_pair_is_verified_and_used() {
  let (json, sig) = signed(5, "2026-11-14T12:00:00Z");
  let (url, log) = serve_pairs(json, sig, |_| (Some("0123abcd"), Some("0123abcd")));
  let dir = temp_dir("pair-match");
  let answer = check_fetched(
    &dir,
    LOCAL.fetch(&url),
    &test_trust(),
    SAMPLE_FIRST,
    "stable",
    NOW,
  );
  assert!(
    matches!(answer, Ok(Verdict::Available { .. })),
    "{answer:?}"
  );
  let log = log.lock().unwrap();
  assert_eq!(log.len(), 2);
  log.iter().for_each(assert_plain);
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_mixed_pair_is_fetched_again_past_the_caches_then_used() {
  let (json, sig) = signed(5, "2026-11-14T12:00:00Z");
  // The edge still has the old signature for the first fetch.
  let (url, log) = serve_pairs(json, sig, |n| {
    if n == 0 {
      (Some("new"), Some("old"))
    } else {
      (Some("new"), Some("new"))
    }
  });
  let dir = temp_dir("pair-mixed-then-good");
  let answer = check_fetched(
    &dir,
    LOCAL.fetch(&url),
    &test_trust(),
    SAMPLE_FIRST,
    "stable",
    NOW,
  );
  assert!(
    matches!(answer, Ok(Verdict::Available { .. })),
    "{answer:?}"
  );
  let log = log.lock().unwrap();
  assert_eq!(log.len(), 4);
  assert_plain(&log[0]);
  assert_plain(&log[1]);
  assert_fresh_pair(&log[2], &log[3]);
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_pair_mixed_forever_is_a_quiet_unavailable_never_a_refusal() {
  let json = sample(9, "2026-11-14T12:00:00Z");
  // The signature would not verify either: it must not be reported.
  let sig = sign_with(&OTHER_SECRET, DOMAIN, &json);
  let (url, log) = serve_pairs(json, sig, |_| (Some("aaaa"), Some("bbbb")));
  let t = test_trust();
  let dir = temp_dir("pair-mixed-forever");
  let (held_json, held_sig) = signed(5, "2026-11-14T12:00:00Z");
  store(&dir, &Held::verify(&held_json, &held_sig, &t).unwrap()).unwrap();
  let started = Instant::now();
  let answer = check_fetched(&dir, LOCAL.fetch(&url), &t, SAMPLE_FIRST, "stable", NOW);
  assert!(matches!(answer, Err(Error::Unavailable(_))), "{answer:?}");
  assert_eq!(notice(&answer).payload["kind"], "unavailable");
  assert_eq!(load_held(&dir, &t).unwrap().feed.sequence, 5);
  assert!(started.elapsed() < Duration::from_secs(10));
  let log = log.lock().unwrap();
  // One fetch and two retries of both parts, then nothing.
  assert_eq!(log.len(), 2 * (1 + MIXED_RETRIES));
  assert_plain(&log[0]);
  assert_plain(&log[1]);
  assert_fresh_pair(&log[2], &log[3]);
  assert_fresh_pair(&log[4], &log[5]);
  assert_ne!(log[2].query, log[4].query, "each retry has its own query");
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn without_pair_headers_the_pair_is_verified_as_before() {
  let t = test_trust();
  let (json, sig) = signed(5, "2026-11-14T12:00:00Z");
  // Neither answer names a pair: used, and verified.
  let (url, log) = serve_pairs(json.clone(), sig.clone(), |_| (None, None));
  let dir = temp_dir("pair-absent");
  let answer = check_fetched(&dir, LOCAL.fetch(&url), &t, SAMPLE_FIRST, "stable", NOW);
  assert!(matches!(answer, Ok(Verdict::Available { .. })));
  assert_eq!(log.lock().unwrap().len(), 2);
  // A bad signature with no pair headers is refused, as today.
  let bad = sign_with(&OTHER_SECRET, DOMAIN, &json);
  let (url, _) = serve_pairs(json.clone(), bad.clone(), |_| (None, None));
  assert!(matches!(
    check_fetched(&dir, LOCAL.fetch(&url), &t, SAMPLE_FIRST, "stable", NOW),
    Err(Error::UnknownKey(_))
  ));
  // And with matching headers.
  let (url, _) = serve_pairs(json.clone(), bad, |_| (Some("cafe"), Some("cafe")));
  let refused = check_fetched(&dir, LOCAL.fetch(&url), &t, SAMPLE_FIRST, "stable", NOW);
  assert!(matches!(refused, Err(Error::UnknownKey(_))));
  assert_eq!(notice(&refused).payload["kind"], "refused");
  // Only one answer names a pair: mixed.
  let (url, log) = serve_pairs(json, sig, |_| (None, Some("cafe")));
  assert!(matches!(LOCAL.fetch(&url), Err(Error::Unavailable(_))));
  assert_eq!(log.lock().unwrap().len(), 2 * (1 + MIXED_RETRIES));
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn oversized_answers_are_refused_not_truncated() {
  let (_, sig) = signed(5, "2026-11-14T12:00:00Z");
  let (url, _) = serve_pairs(vec![b' '; MAX_FEED_BYTES + 1], sig.clone(), |_| {
    (None, None)
  });
  assert_eq!(
    LOCAL.fetch(&url).unwrap_err(),
    Error::TooLarge("releases.json")
  );
  let (url, _) = serve_pairs(b"{}".to_vec(), vec![b' '; 1025], |_| (None, None));
  assert_eq!(
    LOCAL.fetch(&url).unwrap_err(),
    Error::TooLarge("releases.json.sig")
  );
  // At the limits: read whole (and then verified by the caller).
  let (url, _) = serve_pairs(vec![b' '; MAX_FEED_BYTES], vec![b' '; 1024], |_| {
    (None, None)
  });
  let (json, sig) = LOCAL.fetch(&url).unwrap();
  assert_eq!((json.len(), sig.len()), (MAX_FEED_BYTES, 1024));
  // An address with a query is refused: the retry adds its own.
  assert!(!url_ok("https://6529.io/desktop/releases.json?x=1"));
  assert!(matches!(
    LOCAL.fetch(&format!("{url}?x=1")),
    Err(Error::Unavailable(_))
  ));
}

/// Checks a list folder's `releases.json` and `.sig` (or its
/// `releases.bundle.json`) with the app's own code, by hand:
/// `DESKTOP_CHECK_LIST=<folder> [DESKTOP_CHECK_TRUST=test] cargo test --lib
/// updates::tests::check_list_from_env -- --ignored --nocapture`.
/// `release` (the default) is the build's own trust; `test` the TEST key.
#[test]
#[ignore]
fn check_list_from_env() {
  use base64::Engine;
  let dir =
    std::path::PathBuf::from(std::env::var("DESKTOP_CHECK_LIST").expect("DESKTOP_CHECK_LIST"));
  let trust = match std::env::var("DESKTOP_CHECK_TRUST").as_deref() {
    Ok("test") => test_trust(),
    _ => Trust::desktop(),
  };
  let (json, sig) = match std::fs::read(dir.join("releases.bundle.json")) {
    Ok(bundle) => {
      let v: serde_json::Value = serde_json::from_slice(&bundle).unwrap();
      let b64 = base64::engine::general_purpose::STANDARD;
      (
        b64.decode(v["list"].as_str().unwrap()).unwrap(),
        b64.decode(v["signature"].as_str().unwrap()).unwrap(),
      )
    }
    Err(_) => (
      std::fs::read(dir.join("releases.json")).unwrap(),
      std::fs::read(dir.join("releases.json.sig")).unwrap(),
    ),
  };
  let feed = verify(&json, &sig, &trust).expect("the list verifies");
  println!(
    "verified: sequence {}, {} releases",
    feed.sequence,
    feed.releases.len()
  );
  println!("  {}", pq::check(&json, trust.pq_keys).words());
  let now = std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .unwrap()
    .as_secs();
  let newest = &feed.releases[0].version;
  for (running, channel) in [
    ("0.0.1", "stable"),
    ("0.0.1", "test"),
    (newest.as_str(), "stable"),
    (newest.as_str(), "test"),
  ] {
    let n = notice(&decide(None, (&json, &sig), &trust, running, channel, now).verdict);
    println!("  a {channel} build {running}: {} {}", n.event, n.payload);
  }
}

/// Writes testdata/desktop-releases.json(.sig), a list from before the
/// co-signature (no member). Run by hand:
/// cargo test --lib updates::tests::write_desktop_vector -- --ignored
#[cfg(not(feature = "rehearsal"))]
#[test]
#[ignore]
fn write_desktop_vector() {
  let json = sample(1_794_657_600, "2026-11-14T12:00:00Z");
  let sig = sign_with(&TEST_SECRET, DOMAIN, &json);
  let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/updates/testdata");
  std::fs::write(dir.join("desktop-releases.json"), &json).unwrap();
  std::fs::write(dir.join("desktop-releases.json.sig"), &sig).unwrap();
  println!("test key {}", hex(&public_key(&TEST_SECRET)));
}

#[test]
fn a_sequence_more_than_a_day_after_published_is_refused() {
  // The live list: sequence 1794885329, published 2026-11-17T03:15:29Z (the
  // same second): accepted.
  let live = Feed::parse(&sample(1_794_885_329, "2026-11-17T03:15:29Z")).unwrap();
  assert_eq!(live.sequence, live.published_unix());
  // Up to a day ahead (several signings in one second, a slow clock): fine.
  assert!(Feed::parse(&sample(1_794_885_329 + 86_400, "2026-11-17T03:15:29Z")).is_ok());
  // A huge sequence that would freeze every floor: refused.
  assert!(matches!(
    Feed::parse(&sample(1_794_885_329 + 86_401, "2026-11-17T03:15:29Z")),
    Err(Error::Invalid(m)) if m.contains("more than a day")
  ));
  assert!(Feed::parse(&sample(u64::MAX, "2026-11-17T03:15:29Z")).is_err());
}

// ---- The post-quantum co-signature (pq.rs) ----

#[derive(serde::Deserialize)]
struct PqVectors {
  domain: String,
  algorithm: String,
  public_key: String,
  key_id: String,
  cases: Vec<PqCase>,
}

#[derive(serde::Deserialize)]
struct PqCase {
  name: String,
  expect: String,
  list: String,
}

/// testdata/pq-cosign.json, written with OpenSSL and a test key (never
/// Desktop's) by make_pq_vectors.py beside it: the validator's cases in
/// Desktop's domain.
fn pq_vectors() -> PqVectors {
  serde_json::from_str(include_str!("testdata/pq-cosign.json")).unwrap()
}

fn unhex(s: &str) -> Vec<u8> {
  (0..s.len())
    .step_by(2)
    .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
    .collect()
}

fn pq_kind(c: &PqCheck) -> &'static str {
  match c {
    PqCheck::Absent => "absent",
    PqCheck::Verified(_) => "verified",
    PqCheck::Failed(_) => "failed",
    PqCheck::Unknown => "unknown",
    PqCheck::Malformed(_) => "malformed",
  }
}

/// `body` with the member holding `entries` (JSON objects, comma
/// separated) put last, as the signing tool writes it.
fn with_member(body: &[u8], entries: &str) -> Vec<u8> {
  let end = body.strip_suffix(b"\n").unwrap_or(body);
  let mut out = end[..end.len() - 1].to_vec();
  out.extend_from_slice(format!(",\"{}\":[{entries}]}}", pq::FIELD).as_bytes());
  out.extend_from_slice(&body[end.len()..]);
  out
}

/// An entry by Desktop's key with a signature of the right size (4,627 zero
/// bytes) that is not Desktop's.
fn zero_entry() -> String {
  format!(
    "{{\"algorithm\":\"{}\",\"key\":\"{}\",\"signature\":\"{}AA==\"}}",
    pq::ML_DSA_87,
    pq::RELEASES_PQ_KEY_ID,
    "A".repeat(6168)
  )
}

/// Each vector gives its verdict with the vectors' test key, and only the
/// verified ones are taken (`pq::require`). The vectors were made with
/// OpenSSL, so this also checks aws-lc-rs against another ML-DSA
/// implementation.
#[test]
fn every_pq_vector_gives_its_verdict() {
  let v = pq_vectors();
  assert_eq!(v.domain.as_bytes(), DOMAIN);
  assert_eq!(v.algorithm, pq::ML_DSA_87);
  let pk = unhex(&v.public_key);
  assert_eq!(pk.len(), pq::ML_DSA_87_PUBLIC_KEY_BYTES);
  let keys = [PqKey {
    algorithm: pq::ML_DSA_87,
    id: &v.key_id,
    public_key: &pk,
  }];
  assert_eq!(v.cases.len(), 23);
  let mut taken = Vec::new();
  for c in &v.cases {
    let got = pq::check(c.list.as_bytes(), &keys);
    assert_eq!(pq_kind(&got), c.expect, "{}: {got:?}", c.name);
    let rule = pq::require(c.list.as_bytes(), &keys);
    assert_eq!(rule.is_ok(), c.expect == "verified", "{}: {rule:?}", c.name);
    if rule.is_ok() {
      taken.push(c.name.as_str());
    }
  }
  assert_eq!(
    taken,
    [
      "co-signed",
      "co-signed, no line break at the end",
      "the key id in capitals",
      "an unknown algorithm, then a good signature",
      "a real list, co-signed",
    ]
  );
}

/// The test key's id is what the vectors say: keccak-256 of the key.
#[test]
fn a_pq_key_id_is_keccak_of_the_key() {
  let v = pq_vectors();
  let pk = unhex(&v.public_key);
  assert_eq!(format!("0x{}", hex(&keccak256(&pk)[..20])), v.key_id);
}

/// The key the tests co-sign with (aws-lc-rs, from seed [0x65; 32]) is the
/// vectors' key (OpenSSL, from the same seed), the release tool's dry-run
/// key, and the key a rehearsal build trusts, id 0x1424d792...2501.
#[test]
fn the_test_cosigning_key_is_the_vectors_and_the_rehearsal_key() {
  use aws_lc_rs::signature::KeyPair as _;
  let key = pq_test_key();
  let pk: &[u8] = key.public_key().as_ref();
  assert_eq!(pk.len(), pq::ML_DSA_87_PUBLIC_KEY_BYTES);
  let id = format!("0x{}", hex(&keccak256(pk)[..20]));
  assert_eq!(id, "0x1424d792f069405597873acf4f2970d2e8812501");
  assert_eq!(id, pq::REHEARSAL_PQ_KEY_ID);
  assert_eq!(pk, &pq::REHEARSAL_PQ_KEY[..]);
  let v = pq_vectors();
  assert_eq!(v.key_id, id);
  assert_eq!(unhex(&v.public_key), pk);
  let tool = include_str!("../../../packaging/signing/releases_feed.py");
  assert!(tool.contains(&format!("PQ_TEST_KEY_ID = \"{id}\"")));
  assert!(tool.contains("PQ_TEST_SEED = bytes([0x65]) * 32"));
  // Its co-signature verifies with the vectors' key.
  let body = sample(5, "2026-11-14T12:00:00Z");
  assert_eq!(
    pq::check(&cosigned(&body), TEST_PQ_KEYS),
    PqCheck::Verified(vec![id])
  );
}

/// A release build takes only 6529's co-signature; a rehearsal build also
/// the test key's, as it also takes the TEST key's signature.
#[test]
fn the_build_trusts_6529s_pq_key_and_a_rehearsal_build_the_test_key() {
  #[cfg(not(feature = "rehearsal"))]
  assert_eq!(TRUSTED_PQ_KEYS, pq::PQ_KEYS);
  #[cfg(feature = "rehearsal")]
  assert_eq!(TRUSTED_PQ_KEYS, &[pq::RELEASES_PQ, pq::REHEARSAL_PQ]);
  assert_eq!(Trust::desktop().pq_keys, TRUSTED_PQ_KEYS);
  assert_eq!(pq::PQ_KEYS, &[pq::RELEASES_PQ]);
}

/// The built-in key is KMS `alias/6529-desktop-releases-pq`, its id matches
/// it, and the page and the signing tool name the same key.
#[test]
fn desktops_pq_key_is_the_kms_key() {
  use sha2::Digest;
  assert_eq!(
    format!("0x{}", hex(&keccak256(&pq::RELEASES_PQ_KEY)[..20])),
    pq::RELEASES_PQ_KEY_ID
  );
  let sha256 = hex(&sha2::Sha256::digest(pq::RELEASES_PQ_KEY));
  assert_eq!(
    sha256,
    "b038c24336e7d147a46844669fa2dd440c0cbc0cb2d55c7ac4ddc1669669667e"
  );
  assert_eq!(pq::PQ_KEYS.len(), 1);
  assert_eq!(pq::PQ_KEYS[0].public_key, &pq::RELEASES_PQ_KEY[..]);
  assert_eq!(pq::PQ_KEYS[0].id, pq::RELEASES_PQ_KEY_ID);
  assert_eq!(pq::PQ_KEYS[0].algorithm, pq::ML_DSA_87);
  let docs = include_str!("../../../docs/updates.md");
  for fact in [
    pq::RELEASES_PQ_KEY_ID,
    sha256.as_str(),
    "alias/6529-desktop-releases-pq",
  ] {
    assert!(docs.contains(fact), "docs/updates.md lacks {fact}");
  }
  let tool = include_str!("../../../packaging/signing/releases_feed.py");
  assert!(tool.contains(&format!("PQ_KEY_ID = \"{}\"", pq::RELEASES_PQ_KEY_ID)));
  assert!(tool.contains(&format!("PQ_KEY_SHA256 = \"{sha256}\"")));
}

/// A list co-signed by the vectors' test key isn't co-signed by 6529: the
/// built-in keys don't know it.
#[test]
fn the_pq_test_key_is_not_desktops() {
  let v = pq_vectors();
  let cosigned = v.cases.iter().find(|c| c.expect == "verified").unwrap();
  assert_eq!(
    pq::check(cosigned.list.as_bytes(), pq::PQ_KEYS),
    PqCheck::Unknown
  );
}

/// The member changes nothing else the app reads: the same list, the same
/// ECDSA check over the whole file, the same envelope. Released versions
/// read it the same way, because feed.rs ignores fields it does not use.
#[test]
fn the_pq_member_changes_nothing_else() {
  let body = sample(5, "2026-11-14T12:00:00Z");
  let entry = pq_entry(&body);
  let json = with_member(&body, &entry);
  assert_eq!(Feed::parse(&json).unwrap(), Feed::parse(&body).unwrap());
  let t = test_trust();
  let sig = sign_with(&TEST_SECRET, DOMAIN, &json);
  let held = Held::verify(&json, &sig, &t).unwrap();
  assert_eq!(held.feed, Feed::parse(&body).unwrap());
  assert_eq!(held.json, json);
  assert_eq!(
    open_envelope(&envelope(&json, &sig)),
    Some((&json[..], &sig[..]))
  );
  // The ECDSA signature covers the member too.
  assert_eq!(verify(&body, &sig, &t).unwrap_err(), Error::BadSignature);
  // What the co-signature covers is the list as it was before the member
  // went in.
  let (cut, array) = pq::split(&json).unwrap().unwrap();
  assert_eq!(cut, body);
  assert_eq!(array, format!("[{entry}]").as_bytes());
  // An entry by Desktop's key that isn't Desktop's signature fails.
  assert_eq!(
    pq::check(&with_member(&body, &zero_entry()), pq::PQ_KEYS),
    PqCheck::Failed(vec![pq::RELEASES_PQ_KEY_ID.to_string()])
  );
}

#[test]
fn a_list_without_a_pq_member_is_absent_and_a_misplaced_one_is_malformed() {
  let body = sample(5, "2026-11-14T12:00:00Z");
  assert_eq!(pq::split(&body).unwrap(), None);
  assert_eq!(pq::check(&body, pq::PQ_KEYS), PqCheck::Absent);
  let first = String::from_utf8(body.clone())
    .unwrap()
    .replacen('{', "{\"pq_signatures\":{},", 1);
  assert!(matches!(
    pq::check(first.as_bytes(), pq::PQ_KEYS),
    PqCheck::Malformed(_)
  ));
  let too_many = with_member(
    &body,
    &["{\"algorithm\":\"x\",\"key\":\"y\",\"signature\":\"z\"}"; 9].join(","),
  );
  assert!(matches!(
    pq::check(&too_many, pq::PQ_KEYS),
    PqCheck::Malformed(_)
  ));
}

#[test]
fn a_long_pq_reason_is_cut() {
  use super::pq::{capped, MAX_REASON_CHARS};
  assert_eq!(capped("short"), "short");
  assert_eq!(
    capped(&"x".repeat(500)).chars().count(),
    MAX_REASON_CHARS + 3
  );
  assert_eq!(
    capped(&"Ã©".repeat(200)).chars().count(),
    MAX_REASON_CHARS + 3
  );
}

#[test]
fn only_a_pq_failure_or_an_unreadable_member_warns() {
  assert!(!PqCheck::Absent.warns());
  assert!(!PqCheck::Verified(vec!["0x1".into()]).warns());
  assert!(!PqCheck::Unknown.warns());
  assert!(PqCheck::Failed(vec!["0x1".into()]).warns());
  assert!(PqCheck::Malformed("x".into()).warns());
  assert!(PqCheck::Verified(vec![pq::RELEASES_PQ_KEY_ID.into()])
    .words()
    .contains(pq::RELEASES_PQ_KEY_ID));
  assert_eq!(
    PqCheck::Absent.line(7),
    "release list 7: no post-quantum co-signature"
  );
  assert!(PqCheck::Malformed("x".into())
    .line(7)
    .starts_with("warning: release list 7: "));
}

/// A newer list kept is said once in the log with the key that verified its
/// co-signature. A newer list whose co-signature doesn't verify is refused:
/// not kept and not said; the refusal is the check's answer.
#[test]
fn a_newer_list_kept_is_said_once_with_its_pq_key() {
  let t = test_trust();
  let dir = temp_dir("pq-said");
  let lines = Mutex::new(Vec::<String>::new());
  let log = |line: &str| lines.lock().unwrap().push(line.to_string());
  let check = |pair: (Vec<u8>, Vec<u8>)| {
    check_fetched_with_log(&dir, Ok(pair), &t, SAMPLE_FIRST, "stable", NOW, &log)
  };
  let first = signed(5, "2026-11-14T12:00:00Z");
  assert!(matches!(
    check(first.clone()),
    Ok(Verdict::Available { sequence: 5, .. })
  ));
  let verified = format!(
    "release list 5: post-quantum co-signature verified (key {})",
    pq::REHEARSAL_PQ_KEY_ID
  );
  assert_eq!(*lines.lock().unwrap(), [verified]);
  // The same list again keeps nothing and says nothing.
  assert!(check(first).is_ok());
  assert_eq!(lines.lock().unwrap().len(), 1);
  // A newer list whose co-signature does not verify: refused, the floor
  // kept, nothing said.
  assert_eq!(
    check(changed_after_cosigning(6)).unwrap_err(),
    Error::PqFailed
  );
  assert_eq!(load_held(&dir, &t).unwrap().feed.sequence, 5);
  assert_eq!(lines.lock().unwrap().len(), 1);
  let _ = std::fs::remove_dir_all(&dir);
}

// ---- The co-signature is required (from 0.1.0-rc.6) ----

/// The sample signed with the TEST key and no co-signature: a list as the
/// tool wrote it before the co-signature, or a dry run without OpenSSL.
fn signed_alone(sequence: u64, published: &str) -> (Vec<u8>, Vec<u8>) {
  let json = sample(sequence, published);
  let sig = sign_with(&TEST_SECRET, DOMAIN, &json);
  (json, sig)
}

/// The sample co-signed by the test key, then changed (its sequence plus
/// one), then signed with the TEST key: the ECDSA signature verifies, the
/// co-signature does not.
fn changed_after_cosigning(sequence: u64) -> (Vec<u8>, Vec<u8>) {
  let json = String::from_utf8(cosigned(&sample(sequence, "2026-11-14T12:00:00Z")))
    .unwrap()
    .replacen(
      &format!("\"sequence\":{sequence}"),
      &format!("\"sequence\":{}", sequence + 1),
      1,
    )
    .into_bytes();
  let sig = sign_with(&TEST_SECRET, DOMAIN, &json);
  (json, sig)
}

#[test]
fn security_signature_refusals_have_matching_localization_codes() {
  use super::auto::{machine::State, status};
  for (error, code) in [
    (Error::PqAbsent, Some("pq_absent")),
    (Error::PqFailed, Some("pq_failed")),
    (Error::PqUnknown, Some("pq_unknown")),
    (
      Error::PqMalformed("internal detail".into()),
      Some("pq_malformed"),
    ),
    (Error::BadSignature, None),
  ] {
    let n = notice(&Err(error.clone()));
    assert_eq!(n.payload["kind"], "refused");
    assert_eq!(n.payload["message"], error.to_string());
    assert_eq!(
      n.payload.get("reason"),
      code.map(serde_json::Value::from).as_ref()
    );
    let mut f = status::Facts {
      checked: Some(Err(error)),
      ..Default::default()
    };
    let ui = status::state(&State::default(), &f, NOW);
    assert_eq!(ui["id"], "U3");
    assert_eq!(ui.get("reason"), n.payload.get("reason"));
    assert!(!ui.to_string().contains("internal detail"));
    assert!(!n.payload.to_string().contains("internal detail"));
    f.newer = Some(("1.0.0".into(), false));
    assert!(status::state(&State::default(), &f, NOW)
      .get("reason")
      .is_none());
  }
}

/// The page's message for `e`, which it hears as a refusal, as other
/// refusals are.
fn refusal_words(e: Error) -> String {
  let n = notice(&Err(e));
  assert_eq!(n.event, ERROR);
  assert_eq!(n.payload["kind"], "refused");
  n.payload["message"].as_str().unwrap().to_string()
}

/// A list signed with a trusted key but without a co-signature is refused
/// whole: not taken, not kept, not said in the log; the page hears a
/// refusal in plain words.
#[test]
fn a_list_without_a_cosignature_is_refused() {
  let t = test_trust();
  let (json, sig) = signed_alone(5, "2026-11-14T12:00:00Z");
  verify_ecdsa(&json, &sig, &t).unwrap();
  assert_eq!(verify(&json, &sig, &t).unwrap_err(), Error::PqAbsent);
  assert_eq!(Held::verify(&json, &sig, &t).unwrap_err(), Error::PqAbsent);
  let o = decide(None, (&json, &sig), &t, SAMPLE_FIRST, "stable", NOW);
  assert_eq!(o.verdict.clone().unwrap_err(), Error::PqAbsent);
  assert!(o.keep.is_none());
  assert_eq!(
    refusal_words(Error::PqAbsent),
    "6529's release list is missing a security signature this version needs"
  );
  let dir = temp_dir("pq-absent");
  let lines = Mutex::new(Vec::<String>::new());
  let log = |line: &str| lines.lock().unwrap().push(line.to_string());
  let answer = check_fetched_with_log(&dir, Ok((json, sig)), &t, SAMPLE_FIRST, "stable", NOW, &log);
  assert_eq!(answer.unwrap_err(), Error::PqAbsent);
  assert!(load_held(&dir, &t).is_none());
  assert!(lines.lock().unwrap().is_empty());
  let _ = std::fs::remove_dir_all(&dir);
}

/// A co-signature by a trusted key that doesn't verify refuses the list:
/// the list changed after it was co-signed, one character of the signature
/// changed, or the signature made over the list with the member in it.
#[test]
fn a_list_whose_cosignature_fails_is_refused() {
  let t = test_trust();
  let (json, sig) = changed_after_cosigning(5);
  verify_ecdsa(&json, &sig, &t).unwrap();
  assert_eq!(verify(&json, &sig, &t).unwrap_err(), Error::PqFailed);
  let body = sample(5, "2026-11-14T12:00:00Z");
  let mut flipped = String::from_utf8(cosigned(&body)).unwrap();
  let at = flipped.find("\"signature\":\"").unwrap() + "\"signature\":\"".len() + 100;
  let other = if &flipped[at..=at] == "A" { "B" } else { "A" };
  flipped.replace_range(at..=at, other);
  let sig = sign_with(&TEST_SECRET, DOMAIN, flipped.as_bytes());
  assert_eq!(
    verify(flipped.as_bytes(), &sig, &t).unwrap_err(),
    Error::PqFailed
  );
  let over_member = with_member(&body, &pq_entry(&cosigned(&body)));
  let sig = sign_with(&TEST_SECRET, DOMAIN, &over_member);
  assert_eq!(verify(&over_member, &sig, &t).unwrap_err(), Error::PqFailed);
  assert_eq!(
    refusal_words(Error::PqFailed),
    "6529's release list has a security signature that doesn't verify"
  );
}

/// A co-signature by a key the build doesn't trust refuses the list: the
/// test key's under 6529's keys (as a release build), and an entry naming
/// Desktop's key under the test key's trust.
#[test]
fn a_cosignature_by_an_unknown_key_is_refused() {
  let (json, sig) = signed(5, "2026-11-14T12:00:00Z");
  let release_pq = Trust {
    pq_keys: pq::PQ_KEYS,
    ..test_trust()
  };
  verify_ecdsa(&json, &sig, &release_pq).unwrap();
  assert_eq!(
    verify(&json, &sig, &release_pq).unwrap_err(),
    Error::PqUnknown
  );
  let t = test_trust();
  assert!(verify(&json, &sig, &t).is_ok());
  let other = with_member(&sample(5, "2026-11-14T12:00:00Z"), &zero_entry());
  let other_sig = sign_with(&TEST_SECRET, DOMAIN, &other);
  assert_eq!(
    verify(&other, &other_sig, &t).unwrap_err(),
    Error::PqUnknown
  );
  assert_eq!(
    refusal_words(Error::PqUnknown),
    "6529's release list has a security signature by a key this version doesn't know"
  );
}

/// A member that can't be read refuses the list, with why: empty, first
/// instead of last, followed by another member, or more entries than 8.
#[test]
fn a_malformed_cosignature_is_refused() {
  let t = test_trust();
  let body = sample(5, "2026-11-14T12:00:00Z");
  let refused = |json: &[u8]| {
    let sig = sign_with(&TEST_SECRET, DOMAIN, json);
    verify_ecdsa(json, &sig, &t).unwrap();
    verify(json, &sig, &t).unwrap_err()
  };
  let empty = refused(&with_member(&body, ""));
  assert_eq!(
    empty,
    Error::PqMalformed("pq_signatures holds 0 entries, not 1 to 8".into())
  );
  let words = refusal_words(empty.clone());
  assert!(!words.contains("pq_signatures"));
  assert_eq!(
    words,
    "6529's release list has a security signature that can't be read"
  );
  assert!(held_error_line(&empty).contains("pq_signatures holds 0 entries"));
  let dir = temp_dir("pq-malformed-log");
  let lines = Mutex::new(Vec::new());
  let json = with_member(&body, "");
  let sig = sign_with(&TEST_SECRET, DOMAIN, &json);
  let answer = check_fetched_with_log(
    &dir,
    Ok((json, sig)),
    &t,
    SAMPLE_FIRST,
    "stable",
    NOW,
    &|line| {
      lines.lock().unwrap().push(line.to_string());
    },
  );
  assert_eq!(answer.unwrap_err(), empty);
  assert!(lines.lock().unwrap()[0].contains("pq_signatures holds 0 entries"));
  assert!(!held_path(&dir).exists());
  let _ = std::fs::remove_dir_all(dir);
  let first = String::from_utf8(body.clone()).unwrap().replacen(
    '{',
    &format!("{{\"pq_signatures\":[{}],", pq_entry(&body)),
    1,
  );
  assert!(matches!(refused(first.as_bytes()), Error::PqMalformed(_)));
  let after = String::from_utf8(cosigned(&body))
    .unwrap()
    .replace("]}\n", "],\"note\":\"x\"}\n");
  assert!(matches!(refused(after.as_bytes()), Error::PqMalformed(_)));
  let nine = with_member(
    &body,
    &["{\"algorithm\":\"x\",\"key\":\"y\",\"signature\":\"z\"}"; 9].join(","),
  );
  assert!(matches!(refused(&nine), Error::PqMalformed(_)));
}

/// A list co-signed by a trusted key is taken: verified, held, kept on disk,
/// answered, and said in the log with its key. An entry by a key the build
/// doesn't know beside it is skipped.
#[test]
fn a_verified_cosignature_is_taken() {
  let t = test_trust();
  let (json, sig) = signed(5, "2026-11-14T12:00:00Z");
  assert_eq!(pq::require(&json, t.pq_keys), Ok(()));
  assert_eq!(
    verify(&json, &sig, &t).unwrap(),
    Feed::parse(&sample(5, "2026-11-14T12:00:00Z")).unwrap()
  );
  let dir = temp_dir("pq-taken");
  let lines = Mutex::new(Vec::<String>::new());
  let log = |line: &str| lines.lock().unwrap().push(line.to_string());
  let answer = check_fetched_with_log(&dir, Ok((json, sig)), &t, SAMPLE_FIRST, "stable", NOW, &log);
  assert!(matches!(answer, Ok(Verdict::Available { sequence: 5, .. })));
  assert_eq!(load_held(&dir, &t).unwrap().feed.sequence, 5);
  let verified = format!(
    "release list 5: post-quantum co-signature verified (key {})",
    pq::REHEARSAL_PQ_KEY_ID
  );
  assert_eq!(*lines.lock().unwrap(), [verified]);
  let body = sample(6, "2026-11-14T12:00:00Z");
  let both = with_member(&body, &format!("{},{}", zero_entry(), pq_entry(&body)));
  let both_sig = sign_with(&TEST_SECRET, DOMAIN, &both);
  assert_eq!(verify(&both, &both_sig, &t).unwrap().sequence, 6);
  let _ = std::fs::remove_dir_all(&dir);
}

/// A list an earlier release kept without a co-signature is not held: the
/// app holds none, and `read_held` says why. A check that can't reach the
/// list says it couldn't check, as with no list; the same list fetched again
/// is refused, replaces nothing, and the page's state says so calmly; the
/// next co-signed list is kept in its place.
#[test]
fn a_held_list_without_a_cosignature_is_not_held() {
  use super::auto::{machine::State, status};
  let t = test_trust();
  let dir = temp_dir("pq-held");
  // As 0.1.0-rc.5 kept it: its ECDSA signature verifies.
  let (old, old_sig) = signed_alone(9, "2026-11-14T12:00:00Z");
  verify_ecdsa(&old, &old_sig, &t).unwrap();
  let path = held_path(&dir);
  std::fs::create_dir_all(path.parent().unwrap()).unwrap();
  std::fs::write(&path, envelope(&old, &old_sig)).unwrap();
  assert!(load_held(&dir, &t).is_none());
  assert_eq!(read_held(&dir, &t).unwrap_err(), Error::PqAbsent);
  assert!(held_error_line(&Error::PqAbsent).contains("Waiting for a newer verified list"));
  // No list reachable: "couldn't check", as with no list at all.
  let unreachable = Err(Error::Unavailable("releases.json: HTTP 404".into()));
  let answer = check_fetched(&dir, unreachable, &t, SAMPLE_FIRST, "stable", NOW);
  assert_eq!(notice(&answer).payload["kind"], "unavailable");
  // The same list again: refused, and nothing replaced.
  let again = Ok((old.clone(), old_sig.clone()));
  let answer = check_fetched(&dir, again, &t, SAMPLE_FIRST, "stable", NOW);
  assert_eq!(answer.clone().unwrap_err(), Error::PqAbsent);
  assert_eq!(std::fs::read(&path).unwrap(), envelope(&old, &old_sig));
  let f = status::Facts {
    running: "0.1.0".into(),
    checked: Some(answer.map(|_| ())),
    ..Default::default()
  };
  let v = status::state(&State::default(), &f, NOW);
  assert_eq!(v["id"], "U3");
  assert_eq!(
    v["headline"],
    "Couldn't check for updates. 6529's release list is missing a security signature this \
     version needs. 6529 Desktop keeps working."
  );
  // The ECDSA-authenticated sequence remains a floor. Neither an older nor
  // a same-sequence co-signed list can replace it or trigger a download.
  for seq in [8, 9] {
    let incoming = signed(seq, "2026-11-14T12:00:00Z");
    let answer = check_fetched(&dir, Ok(incoming), &t, SAMPLE_FIRST, "stable", NOW);
    if seq == 8 {
      assert_eq!(answer, Err(Error::RolledBack(9, 8)));
    } else {
      assert_eq!(answer, Err(Error::SameSequence));
      let reason = answer.as_ref().unwrap_err().to_string();
      assert_eq!(
        reason,
        "6529's release list is not newer than the one this computer already has."
      );
      let facts = status::Facts {
        running: "0.1.0".into(),
        checked: Some(Err(Error::SameSequence)),
        ..Default::default()
      };
      let ui = status::state(&State::default(), &facts, NOW);
      assert_eq!(ui["id"], "U3");
      assert_eq!(ui["headline"], "Couldn't check for updates. 6529's release list is not newer than the one this computer already has. 6529 Desktop keeps working.");
    }
    assert!(download_feed(&answer, load_held(&dir, &t).map(|h| h.feed)).is_none());
    assert_eq!(std::fs::read(&path).unwrap(), envelope(&old, &old_sig));
  }
  // A newer co-signed list is kept in its place.
  let newer = signed(10, "2026-11-14T12:00:00Z");
  let answer = check_fetched(&dir, Ok(newer), &t, SAMPLE_FIRST, "stable", NOW);
  assert!(matches!(
    answer,
    Ok(Verdict::Available { sequence: 10, .. })
  ));
  assert_eq!(read_held(&dir, &t).unwrap().unwrap().feed.sequence, 10);
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_unauthenticated_legacy_sequence_cannot_set_the_floor() {
  let dir = temp_dir("pq-invalid-legacy");
  let t = test_trust();
  let path = held_path(&dir);
  std::fs::create_dir_all(path.parent().unwrap()).unwrap();
  let (old, _) = signed_alone(9, "2026-11-14T12:00:00Z");
  let (_, wrong_sig) = signed_alone(10, "2026-11-14T12:00:00Z");
  std::fs::write(&path, envelope(&old, &wrong_sig)).unwrap();
  assert_eq!(read_held(&dir, &t).unwrap_err(), Error::BadSignature);
  let pair = signed(8, "2026-11-14T12:00:00Z");
  check_fetched(&dir, Ok(pair), &t, SAMPLE_FIRST, "stable", NOW).unwrap();
  assert_eq!(load_held(&dir, &t).unwrap().feed.sequence, 8);
  std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn only_transport_failures_and_replays_can_download_from_a_verified_held_list_after_an_error() {
  let (json, sig) = signed(8, "2026-11-14T12:00:00Z");
  let feed = Held::verify(&json, &sig, &test_trust()).unwrap().feed;
  for answer in [
    assess(&feed, SAMPLE_FIRST, "stable", NOW),
    Err(Error::Unavailable("timed out".into())),
    Err(Error::Unavailable("mixed pair".into())),
    Err(Error::RolledBack(8, 7)),
  ] {
    assert_eq!(download_feed(&answer, Some(feed.clone())).unwrap(), feed);
    assert!(download_feed(&answer, None).is_none());
  }
  for err in [
    Error::BadSignature,
    Error::PqAbsent,
    Error::PqFailed,
    Error::PqUnknown,
    Error::PqMalformed("pq_signatures".into()),
    Error::Malformed("bad JSON".into()),
    Error::TooLarge("releases.json"),
    Error::Stale("2026-08-01T00:00:00Z".into()),
    Error::SameSequence,
    Error::Invalid("invalid".into()),
  ] {
    assert!(download_feed(&Err(err), Some(feed.clone())).is_none());
  }
}

#[test]
fn the_saved_floor_survives_refusals_and_a_failed_replacement() {
  let dir = temp_dir("pq-durable-floor");
  let t = test_trust();
  let published = "2026-11-14T12:00:00Z";
  let log = Mutex::new(Vec::new());
  let check = |pair| {
    check_fetched_with_log(&dir, Ok(pair), &t, SAMPLE_FIRST, "stable", NOW, &|s| {
      log.lock().unwrap().push(s.to_string());
    })
  };
  check(signed(8, published)).unwrap();
  let path = held_path(&dir);
  let original = std::fs::read(&path).unwrap();
  assert_eq!(check(signed_alone(9, published)), Err(Error::PqAbsent));
  assert_eq!(check(changed_after_cosigning(9)), Err(Error::PqFailed));
  assert_eq!(check(signed(7, published)), Err(Error::RolledBack(8, 7)));
  // A directory in place of the temporary file fails even as an administrator.
  let blocked = path.with_file_name("releases.envelope.tmp");
  std::fs::create_dir(&blocked).unwrap();
  let failed = check(signed(9, published));
  assert!(matches!(failed, Err(Error::Storage(_))));
  assert_eq!(notice(&failed).payload["kind"], "unavailable");
  let previous = load_held(&dir, &t).unwrap().feed;
  assert!(download_feed(&failed, Some(previous)).is_none());
  assert_eq!(std::fs::read(&path).unwrap(), original);
  assert_eq!(log.lock().unwrap().len(), 1);
  std::fs::remove_dir(&blocked).unwrap();
  check(signed(9, published)).unwrap();
  assert_eq!(check(signed(8, published)), Err(Error::RolledBack(9, 8)));
  assert_eq!(read_held(&dir, &t).unwrap().unwrap().feed.sequence, 9);
  assert_eq!(log.lock().unwrap().len(), 2);
  std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_cache_is_bounded_and_io_errors_do_not_reset_the_floor() {
  let dir = temp_dir("pq-cache-read");
  let path = held_path(&dir);
  let t = test_trust();
  std::fs::create_dir_all(&path).unwrap();
  let error = read_held(&dir, &t).unwrap_err();
  assert!(matches!(error, Error::Storage(_)));
  let line = held_error_line(&error);
  assert!(line.contains("No new release list can be saved until the saved list can be read"));
  assert!(!line.contains("Waiting for a newer"));
  let (json, sig) = signed(8, "2026-11-14T12:00:00Z");
  let previous = Held::verify(&json, &sig, &t).unwrap().feed;
  let incoming = signed(9, "2026-11-14T12:00:00Z");
  let failed = check_fetched(&dir, Ok(incoming), &t, SAMPLE_FIRST, "stable", NOW);
  assert_eq!(failed, Err(error));
  // Even if the floor becomes readable just after the failed check.
  assert!(download_feed(&failed, Some(previous)).is_none());
  assert!(path.is_dir());
  std::fs::remove_dir(&path).unwrap();
  std::fs::write(&path, vec![0; 13 + MAX_FEED_BYTES + super::MAX_SIG_BYTES]).unwrap();
  assert_eq!(
    read_held(&dir, &t).unwrap_err(),
    Error::TooLarge("saved release list")
  );
  assert!(load_held(&dir, &t).is_none());
  std::fs::remove_dir_all(&dir).unwrap();
}
