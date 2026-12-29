#!/usr/bin/env python3
"""6529 Desktop's signed release list: build, sign, check (docs/updates.md).

Standard library only (Python 3.8+); run with `python -I`. The format, the
signature file and the rules are the validator's (its docs/releases-feed.md),
in Desktop's own domain and with Desktop's own key, so the app's check
(src-tauri/src/updates/) accepts what this writes. packaging/releases-feed.sh
drives it and makes the two KMS calls (the co-signature, then the
signature). The co-signature is checked with the `openssl` command.

    releases_feed.py add FEED_DIR RELEASE_DIR VERSION --notes-file F
                     [--channel test|stable] [--severity normal|urgent]
                     [--reason TEXT] [--notes-url URL] [--date YYYY-MM-DD] [--defer-macos | --manual-macos] [--test-key]
    releases_feed.py digest FEED_DIR          prints the hex digest KMS signs, writes FEED_DIR/digest.bin
    releases_feed.py sign-test FEED_DIR       prints a DER signature (base64) of digest.bin with the TEST key
    releases_feed.py attach FEED_DIR DER_B64 [--test-key]
                                              writes releases.json.sig from a DER signature, checked first
    releases_feed.py verify FEED_DIR [--test-key]
    releases_feed.py set FEED_DIR [--min-supported V] [--deadline YYYY-MM-DDTHH:MM:SSZ]
                     [--deadline-reason TEXT] [--clear-deadline] [--unsafe V=REASON]...
                     [--safe V]... [--allow-newest-unsafe] [--test-key]
                                              the list-wide fields the app acts on (the validator's
                                              `set`): a new sequence, the changes printed first
    releases_feed.py resign FEED_DIR [--test-key]      the same list, a new sequence (the 30-day re-signature)
    releases_feed.py withdraw FEED_DIR VERSION [--test-key]
                                              a superseding list without VERSION, a new sequence
    releases_feed.py bundle FEED_DIR [--test-key]      writes releases.bundle.json (the website's one object)
    releases_feed.py check-bundle FILE [--test-key] [--require-pq] [--match-pair DIR]
                                              a bundle as the website reads it, verified
    releases_feed.py check-transition FILE CURRENT_DIR [--test-key]
                                              verify both lists and the transition before publishing
    releases_feed.py served-check LIST SIG LIST_PAIR SIG_PAIR BUNDLE [--test-key] [--require-pq]
                                              what the site served is the bundle, one pair, verified
    releases_feed.py newest FEED_DIR                   the newest version in the list (unverified)
    releases_feed.py sequence FILE                     a list file's sequence, 0 if none
    releases_feed.py next-sha256 FEED_DIR              SHA-256 of releases.json.next (what `sign` is told)
    releases_feed.py next-newest FEED_DIR              the newest version in releases.json.next
    releases_feed.py summary FILE                      a person's summary of a list file
    releases_feed.py release-files RELEASE_DIR         the files upload-release puts in the bucket, checked
    releases_feed.py spki-matches B64         the KMS public key (SubjectPublicKeyInfo, base64) is the pinned key
    releases_feed.py key                      the pinned key: uncompressed, compressed, address
    releases_feed.py pq-mu FEED_DIR           writes FEED_DIR/pq-mu.bin, the mu KMS co-signs (EXTERNAL_MU)
    releases_feed.py pq-attach FEED_DIR SIG_B64 [--test-key]
                                              puts the co-signature last in releases.json.next, checked first
    releases_feed.py cosign-test FEED_DIR [--test-key]  co-signs releases.json.next with the test key (OpenSSL)
    releases_feed.py pq-spki-matches B64      the second KMS key's public key is the pinned post-quantum key
    releases_feed.py openssl                  the OpenSSL 3.5 or later the co-signature uses, or refuse
    releases_feed.py self-test

`add`, `resign` and `withdraw` write FEED_DIR/releases.json.next (unsigned); then the
post-quantum co-signature goes last in it (`pq-mu`, a KMS signature and
`pq-attach`, or `cosign-test`), and `digest`, a signature and `attach` move
it into place as releases.json with its .sig, so a list in FEED_DIR is
always signed. The sequence is the signing time in Unix seconds, or one more
than the previous list's, whichever is larger.

The co-signature (docs/updates.md, section 3, "The post-quantum
co-signature") is ML-DSA-87 over DOMAIN || 0x00 || the list without its
`pq_signatures` member, made in AWS KMS with a second key and checked here
with OpenSSL 3.5 or later (`OPENSSL`, or `openssl` on PATH) against the key
the app pins. The ECDSA signature covers the list with the member. Whatever
reads or rewrites a list cuts the member out first.

`--test-key` is the dry run: the list is checked against the TEST key
(secret [0x65; 32], the validator's crates/releases TEST_SECRET, never a real
key) instead of the pinned release key, a development build's release folder
is accepted, and a folder that already holds a list signed with the real key
is refused (and the reverse without `--test-key`), so the two never mix.
"""

import base64
import calendar
import hashlib
import hmac
import json
import os
import re
import subprocess
import sys
import tempfile
import time

DOMAIN = b"6529 Desktop releases v1"
# AWS KMS alias/6529-desktop-releases (ECC_SECG_P256K1, SIGN_VERIFY,
# ECDSA_SHA_256 only), in the release-signing account, made 2026-11-14:
# src-tauri/src/updates.rs TRUSTED_KEYS.
KEY_ID = "1cd19a3e-d4c7-46ee-bb45-7ab39381886a"
KEY_HEX = ("04ce7d543fd0fc2711b58d2a43984977e08493da4cb3ab6cd73290ae6d3917beb"
           "b02182f0c54c07a985ff0e7463fb92e9fd339963e95c94d5ac1f278dfc85a2992")
KEY_ADDRESS = "0xf91Ed41FE48448395Ac484f678a2E52fA922d055"
TEST_SECRET = bytes([0x65]) * 32
# The post-quantum co-signature's key: AWS KMS alias/6529-desktop-releases-pq
# (ML_DSA_87, SIGN_VERIFY, ML_DSA_SHAKE_256 only), in the release-signing
# account, made 2026-12-06. Its raw public key is the one the app builds in
# (src-tauri/src/updates/pq.rs RELEASES_PQ_KEY), read from the app's file and
# held to this SHA-256 and id (keccak-256 of the key, first 20 bytes).
PQ_KEY_FILE = os.path.join(os.path.dirname(os.path.abspath(__file__)), os.pardir, os.pardir, "src-tauri", "src",
                           "updates", "keys", "releases-pq.ml-dsa-87.hex")
PQ_KEY_ID = "0xcdf7fa6ca156f0ad41a782424ca1fb5ef843c30c"
PQ_KEY_SHA256 = "b038c24336e7d147a46844669fa2dd440c0cbc0cb2d55c7ac4ddc1669669667e"
# Dry runs, rehearsals and the self-test co-sign with a test key: ML-DSA-87
# from this key-generation seed (the app's vectors' test key), never 6529's.
PQ_TEST_SEED = bytes([0x65]) * 32
PQ_TEST_KEY_ID = "0x1424d792f069405597873acf4f2970d2e8812501"
PQ_ALGORITHM = "ml-dsa-87"
PQ_FIELD = b',"pq_signatures":['
PQ_PK_LEN = 2592
PQ_SIG_LEN = 4627
PQ_SPKI_HEADER = bytes.fromhex("30820a32300b060960864801650304031303820a2100")
MAX_FEED_BYTES = 56 * 1024
# The sequence is never more than a day after `published` (the app's
# feed.rs SEQUENCE_SLACK; the three products' shared rule).
SEQUENCE_SLACK = 86400
# Match the clock tolerance Desktop applies before accepting a release list.
FUTURE_SLACK = 86400
# The app installs nothing from a list older than this (src-tauri/src/updates/
# auto/policy.rs LIST_FRESH_DAYS, the validator's rule); the list is re-signed
# well before it (release standard review P3: every 21 days).
INSTALL_FRESH_DAYS = 30
RESIGN_DAYS = 21
DOWNLOAD_PAGE = "https://6529.io/desktop"
NOTES_URL = "https://6529.io/desktop/releases#{version}"
VERSION_RE = re.compile(r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$")


QUIET = False


def die(msg):
    if QUIET:
        sys.exit(1)
    sys.stderr.write(f"releases_feed: {msg}\n")
    sys.exit(1)

# ----------------------------------------------------------- keccak-256 --

_RC = [
    0x0000000000000001, 0x0000000000008082, 0x800000000000808A, 0x8000000080008000,
    0x000000000000808B, 0x0000000080000001, 0x8000000080008081, 0x8000000000008009,
    0x000000000000008A, 0x0000000000000088, 0x0000000080008009, 0x000000008000000A,
    0x000000008000808B, 0x800000000000008B, 0x8000000000008089, 0x8000000000008003,
    0x8000000000008002, 0x8000000000000080, 0x000000000000800A, 0x800000008000000A,
    0x8000000080008081, 0x8000000000008080, 0x0000000080000001, 0x8000000080008008,
]
_ROT = [[0, 36, 3, 41, 18], [1, 44, 10, 45, 2], [62, 6, 43, 15, 61], [28, 55, 25, 21, 56], [27, 20, 39, 8, 14]]
_M = (1 << 64) - 1


def _rol(x, n):
    return ((x << n) | (x >> (64 - n))) & _M if n else x


def _keccak_f(a):
    for rc in _RC:
        c = [a[x][0] ^ a[x][1] ^ a[x][2] ^ a[x][3] ^ a[x][4] for x in range(5)]
        d = [c[(x - 1) % 5] ^ _rol(c[(x + 1) % 5], 1) for x in range(5)]
        a = [[a[x][y] ^ d[x] for y in range(5)] for x in range(5)]
        b = [[0] * 5 for _ in range(5)]
        for x in range(5):
            for y in range(5):
                b[y][(2 * x + 3 * y) % 5] = _rol(a[x][y], _ROT[x][y])
        a = [[b[x][y] ^ ((~b[(x + 1) % 5][y]) & b[(x + 2) % 5][y]) for y in range(5)] for x in range(5)]
        a[0][0] ^= rc
    return a


def keccak256(data):
    rate = 136
    p = bytearray(data)
    p.append(0x01)
    while len(p) % rate:
        p.append(0)
    p[-1] |= 0x80
    a = [[0] * 5 for _ in range(5)]
    for off in range(0, len(p), rate):
        block = p[off:off + rate]
        for i in range(rate // 8):
            x, y = i % 5, i // 5
            a[x][y] ^= int.from_bytes(block[8 * i:8 * i + 8], "little")
        a = _keccak_f(a)
    return b"".join(a[i % 5][i // 5].to_bytes(8, "little") for i in range(4))


def eip55(addr_hex):
    h = keccak256(addr_hex.encode()).hex()
    return "0x" + "".join(c.upper() if int(h[i], 16) >= 8 else c for i, c in enumerate(addr_hex))


def address_of(pub65):
    return eip55(keccak256(pub65[1:])[12:].hex())

# ------------------------------------------------------------ secp256k1 --

P = 2**256 - 2**32 - 977
N = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141
G = (0x79BE667EF9DCBBAC55A06295CE870B07029BFCDB2DCE28D959F2815B16F81798,
     0x483ADA7726A3C4655DA4FBFC0E1108A8FD17B448A68554199C47D08FFB10D4B8)


def _add(p1, p2):
    if p1 is None:
        return p2
    if p2 is None:
        return p1
    if p1[0] == p2[0] and (p1[1] + p2[1]) % P == 0:
        return None
    if p1 == p2:
        lam = 3 * p1[0] * p1[0] * pow(2 * p1[1], P - 2, P) % P
    else:
        lam = (p2[1] - p1[1]) * pow(p2[0] - p1[0], P - 2, P) % P
    x = (lam * lam - p1[0] - p2[0]) % P
    return (x, (lam * (p1[0] - x) - p1[1]) % P)


def _mul(k, pt):
    r = None
    while k:
        if k & 1:
            r = _add(r, pt)
        pt = _add(pt, pt)
        k >>= 1
    return r


def on_curve(pub65):
    if len(pub65) != 65 or pub65[0] != 4:
        return False
    x, y = int.from_bytes(pub65[1:33], "big"), int.from_bytes(pub65[33:], "big")
    return 0 < x < P and 0 < y < P and (y * y - x ** 3 - 7) % P == 0


def compressed(pub65):
    return bytes([2 + (pub65[64] & 1)]) + pub65[1:33]


def public_of(secret):
    q = _mul(int.from_bytes(secret, "big"), G)
    return b"\x04" + q[0].to_bytes(32, "big") + q[1].to_bytes(32, "big")


def ecdsa_verify(pub65, digest32, r, s):
    if not (1 <= r < N and 1 <= s < N) or not on_curve(pub65):
        return False
    q = (int.from_bytes(pub65[1:33], "big"), int.from_bytes(pub65[33:], "big"))
    z = int.from_bytes(digest32, "big")
    w = pow(s, N - 2, N)
    x = _add(_mul(z * w % N, G), _mul(r * w % N, q))
    return x is not None and x[0] % N == r


def _rfc6979_k(secret, digest32):
    """RFC 6979 section 3.2 with HMAC-SHA256 (qlen = hlen = 256)."""
    x = secret
    h1 = (int.from_bytes(digest32, "big") % N).to_bytes(32, "big")
    v, k = b"\x01" * 32, b"\x00" * 32
    k = hmac.new(k, v + b"\x00" + x + h1, hashlib.sha256).digest()
    v = hmac.new(k, v, hashlib.sha256).digest()
    k = hmac.new(k, v + b"\x01" + x + h1, hashlib.sha256).digest()
    v = hmac.new(k, v, hashlib.sha256).digest()
    while True:
        v = hmac.new(k, v, hashlib.sha256).digest()
        t = int.from_bytes(v, "big")
        if 1 <= t < N:
            return t
        k = hmac.new(k, v + b"\x00", hashlib.sha256).digest()
        v = hmac.new(k, v, hashlib.sha256).digest()


def ecdsa_sign(secret, digest32):
    """A DER signature as KMS returns it (any s); only for the TEST key."""
    d = int.from_bytes(secret, "big")
    z = int.from_bytes(digest32, "big")
    k = _rfc6979_k(secret, digest32)
    r = _mul(k, G)[0] % N
    s = pow(k, N - 2, N) * (z + r * d) % N
    return rs_to_der(r, s)


def _der_int(v):
    b = v.to_bytes((v.bit_length() + 7) // 8 or 1, "big")
    if b[0] & 0x80:
        b = b"\x00" + b
    return b"\x02" + bytes([len(b)]) + b


def rs_to_der(r, s):
    body = _der_int(r) + _der_int(s)
    return b"\x30" + bytes([len(body)]) + body


def der_to_rs(der):
    """KMS's DER ECDSA signature (SEQUENCE of two INTEGERs) as (r, s)."""
    if len(der) < 8 or der[0] != 0x30 or der[1] != len(der) - 2:
        raise ValueError("not a DER ECDSA signature")
    i, out = 2, []
    for _ in range(2):
        if der[i] != 0x02:
            raise ValueError("not a DER INTEGER")
        n = der[i + 1]
        out.append(int.from_bytes(der[i + 2:i + 2 + n], "big"))
        i += 2 + n
    if i != len(der):
        raise ValueError("trailing bytes")
    return out[0], out[1]

# --------------------------------------------------------------- format --


def version_key(v):
    """Semantic Versioning's order: a pre-release below its release."""
    m = VERSION_RE.match(v)
    if not m:
        raise ValueError(f"version {v!r}: MAJOR.MINOR.PATCH[-pre]")
    core = tuple(int(m.group(i)) for i in (1, 2, 3))
    pre = m.group(4)
    if pre is None:
        return core + ((1,),)
    parts = []
    for p in pre.split("."):
        if p.isdigit():
            if len(p) > 1 and p[0] == "0":
                raise ValueError(f"version {v!r}: a leading zero")
            parts.append((0, int(p), ""))
        else:
            parts.append((1, 0, p))
    return core + ((0, tuple(parts)),)


def canonical(feed):
    """The bytes signed: compact JSON, keys in the order of the validator's
    types (its docs/releases-feed.md section 2.6), absent fields left out, one
    final line break. The app verifies bytes, never re-encodes them."""
    order_feed = ["format", "sequence", "published", "download_page", "min_supported", "deadline",
                  "deadline_reason", "unsafe_versions", "releases"]
    order_rel = ["version", "channel", "severity", "reason", "date", "commit", "software_id", "notes",
                 "notes_url", "files"]
    rels = []
    for r in feed["releases"]:
        o = {k: r[k] for k in order_rel if r.get(k) is not None}
        o["files"] = [{"name": f["name"], "size": f["size"], "sha256": f["sha256"]} for f in r["files"]]
        rels.append(o)
    out = {}
    for k in order_feed:
        if k == "releases":
            out[k] = rels
        elif k == "unsafe_versions":
            # {version, reason} items; an empty list is left out (the validator's form).
            if feed.get(k):
                out[k] = [{"version": u["version"], "reason": u["reason"]} for u in feed[k]]
        elif feed.get(k) is not None:
            out[k] = feed[k]
    return (json.dumps(out, ensure_ascii=False, separators=(",", ":")) + "\n").encode("utf-8")


def digest(feed_bytes):
    return hashlib.sha256(DOMAIN + b"\x00" + feed_bytes).digest()


def utc(t):
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(t))


def plain(s, limit, multiline=False):
    return len(s) <= limit and all(c == "\n" and multiline or ord(c) >= 32 and ord(c) != 127 for c in s)


def https(s):
    return (isinstance(s, str) and len(s) <= 512 and s.startswith("https://") and len(s) > 8
            and s[8] != "/" and plain(s, 512) and not any(c.isspace() for c in s))


# Rehearsal lists (docs/release-checklist.md, 5a): only versions no
# production build ever runs, `0.0.900-rehearsal.N`, signed with the TEST
# key that only rehearsal builds trust. A production list holds none.
REHEARSAL_MODE = False
REHEARSAL_RE = re.compile(r"^0\.0\.900-rehearsal(\.(0|[1-9]\d*))?$")
# The text every rehearsal build holds (src-tauri/src/updates.rs
# REHEARSAL_MARK); a production release folder must not contain it.
REHEARSAL_MARK = b"6529 Desktop REHEARSAL build: trusts the test release key; never ship"
# Why a rehearsal stops without OpenSSL 3.5 or later (releases-feed.sh says
# the same before it writes anything).
REHEARSAL_NEEDS_OPENSSL = ("a rehearsal list needs the post-quantum co-signature (rehearsal builds from "
                           "0.1.0-rc.6 refuse a list without one), and the test key's co-signature needs "
                           "OpenSSL 3.5 or later (ML-DSA): set OPENSSL or put it on PATH")


def is_rehearsal(version):
    pre = version.split("-", 1)[1] if "-" in version else ""
    return pre == "rehearsal" or pre.startswith("rehearsal.")


def parse_utc(s):
    """Unix seconds of a `YYYY-MM-DDTHH:MM:SSZ` time that exists, or None."""
    if not isinstance(s, str) or not re.fullmatch(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z", s):
        return None
    try:
        t = calendar.timegm(time.strptime(s, "%Y-%m-%dT%H:%M:%SZ"))
    except ValueError:
        return None
    return t if utc(t) == s else None


def check_version_kind(v, what):
    """A version named by the list (a release, min_supported, an unsafe
    version): a rehearsal list names only rehearsal versions, any other list
    none."""
    try:
        version_key(v)
    except (ValueError, TypeError, AttributeError) as e:
        raise AssertionError(f"{what}: {e}") from None
    if REHEARSAL_MODE:
        assert REHEARSAL_RE.match(v), \
            f"{what} {v} is not a rehearsal version (0.0.900-rehearsal.N): a rehearsal list holds no other"
    else:
        assert not is_rehearsal(v), f"{what} {v} is a rehearsal version: a production list holds none"


def check(feed):
    """The rules the app checks (src-tauri/src/updates/feed.rs Feed::check),
    so a list the app would refuse is never signed. `min_supported`,
    `deadline`, `deadline_reason` and `unsafe_versions` follow the
    validator's rules (its releases::Feed::check): a deadline needs
    min_supported and is a real UTC time; every reason is one line of at
    most 300 characters; versions are SemVer. The validator's chain fields
    (checkpoints) are never written. A rehearsal list holds only rehearsal
    versions; any other list holds none."""
    assert feed["format"] == 1 and feed["sequence"] >= 1
    published = calendar.timegm(time.strptime(feed["published"], "%Y-%m-%dT%H:%M:%SZ"))
    if published > int(time.time()) + FUTURE_SLACK:
        raise AssertionError("the release list is dated more than a day ahead of this computer's clock")
    assert feed["sequence"] <= published + SEQUENCE_SLACK, \
        f"sequence {feed['sequence']} is more than a day after published {feed['published']}"
    for r in feed["releases"]:
        check_version_kind(r["version"], "release")
    assert re.fullmatch(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z", feed["published"]), feed["published"]
    assert feed.get("download_page") is None or https(feed["download_page"]), "download_page"
    for k in ("checkpoints", "beacon_checkpoint"):
        assert k not in feed, f"{k} is validator-only (Desktop has no chain)"
    if feed.get("min_supported") is not None:
        check_version_kind(feed["min_supported"], "min_supported")
    if feed.get("deadline") is not None:
        assert feed.get("min_supported") is not None, "a deadline needs min_supported"
        assert parse_utc(feed["deadline"]) is not None, f"deadline {feed['deadline']!r} is not YYYY-MM-DDTHH:MM:SSZ"
    if feed.get("deadline_reason") is not None:
        assert plain(feed["deadline_reason"], 300), "deadline_reason: one line of at most 300 characters"
    unsafe = feed.get("unsafe_versions") or []
    assert isinstance(unsafe, list), "unsafe_versions is a list"
    for u in unsafe:
        assert isinstance(u, dict) and set(u) == {"version", "reason"}, "an unsafe_versions item is {version, reason}"
        check_version_kind(u["version"], "unsafe version")
        assert isinstance(u["reason"], str) and u["reason"].strip() and plain(u["reason"], 300), \
            f"unsafe_versions {u['version']}: a reason of one line, at most 300 characters"
    assert len(feed["releases"]) <= 256
    seen, ids = [], []
    for r in feed["releases"]:
        k = version_key(r["version"])
        assert k not in seen, f"{r['version']} twice"
        assert not seen or seen[-1] > k, "newest first"
        seen.append(k)
        assert re.fullmatch(r"[a-z]{1,16}", r["channel"]), r["channel"]
        assert r.get("severity") in (None, "normal", "urgent"), r.get("severity")
        assert r.get("reason") is None or plain(r["reason"], 300), "reason"
        assert re.fullmatch(r"\d{4}-\d{2}-\d{2}", r["date"]), r["date"]
        assert re.fullmatch(r"[0-9a-f]{40}", r["commit"]), r["commit"]
        assert re.fullmatch(r"0x[0-9a-f]{64}", r["software_id"]), r["software_id"]
        assert r["software_id"] not in ids, f"{r['version']}: another release's software_id"
        ids.append(r["software_id"])
        assert r["notes"].strip() and plain(r["notes"], 1000, True) and len(r["notes"].encode("utf-8")) <= 1000,             "notes: plain text, at most 1,000 bytes"
        assert r.get("notes_url") is None or https(r["notes_url"]), "notes_url"
        assert 1 <= len(r["files"]) <= 64
        names = []
        for f in r["files"]:
            assert re.fullmatch(r"[A-Za-z0-9._+-]{1,128}", f["name"]) and not f["name"].startswith("."), f["name"]
            assert f["name"] not in names, f"{f['name']} twice"
            names.append(f["name"])
            assert isinstance(f["size"], int) and f["size"] >= 1, f"{f['name']}: size is 0"
            assert re.fullmatch(r"[0-9a-f]{64}", f["sha256"]), f["name"]

# ----------------------------------------------------------------- keys --


def pinned(test_key):
    """(public key, address) the list in this run is checked against."""
    if test_key or REHEARSAL_MODE:
        pub = public_of(TEST_SECRET)
        return pub, address_of(pub)
    return bytes.fromhex(KEY_HEX), KEY_ADDRESS


def held_key(feed_dir):
    """The address the folder's current list is signed by, if any."""
    p = os.path.join(feed_dir, "releases.json.sig")
    if not os.path.exists(p):
        return None
    with open(p, "rb") as fh:
        return json.loads(fh.read()).get("key", "")


def refuse_mixing(feed_dir, test_key):
    held = held_key(feed_dir)
    if held is None:
        return
    _, want = pinned(test_key)
    if held.lower() != want.lower():
        if test_key:
            die(f"{feed_dir} holds a list signed by {held}, not the TEST key: a dry run uses its own folder")
        die(f"{feed_dir} holds a list signed by {held}, not the release key: use Desktop's real list folder")

# ------------------------------------------- post-quantum co-signature --
# The app's src-tauri/src/updates/pq.rs, and the validator's: an ML-DSA-87
# signature (pure, empty context) over DOMAIN || 0x00 || the list without
# its member, carried as the list's last member:
#   ...,"pq_signatures":[{"algorithm":"ml-dsa-87","key":"0x<key id>","signature":"<base64>"}]}


def pq_key_id(pk):
    return "0x" + keccak256(pk)[:20].hex()


def pq_entry(key_id, sig):
    return {"algorithm": PQ_ALGORITHM, "key": key_id, "signature": base64.b64encode(sig).decode("ascii")}


def with_member(body, entries):
    """`body` (a list ending `}` and a line break) with the member last."""
    end = body[:-1] if body.endswith(b"\n") else body
    assert end.endswith(b"}"), "a list ends with }"
    member = PQ_FIELD + b",".join(json.dumps(e, separators=(",", ":")).encode("ascii") for e in entries) + b"]"
    return end[:-1] + member + b"}" + body[len(end):]


# The member this tool puts last: its length is fixed (fit() keeps room for it).
PQ_MEMBER_BYTES = len(with_member(b"{}\n", [pq_entry(PQ_KEY_ID, bytes(PQ_SIG_LEN))])) - len(b"{}\n")


def pq_split(data):
    """(the list without its member, the member's array or None): the app's
    pq::split. Raises ValueError for a member that is not the list's last."""
    at = data.rfind(PQ_FIELD)
    if at < 0:
        if b'"pq_signatures"' in data:
            raise ValueError("pq_signatures is not an array at the end of the list")
        return data, None
    end = data[:-1] if data.endswith(b"\n") else data
    if not end.endswith(b"]}"):
        raise ValueError("pq_signatures is not the list's last member")
    close = len(end) - 1
    return data[:at] + data[close:], data[at + len(PQ_FIELD) - 1:close]


def without_member(data):
    """The list without its co-signature member: what the co-signature
    covers, what a person reads, and what is re-read or rewritten."""
    try:
        return pq_split(data)[0]
    except ValueError as e:
        die(f"releases.json: {e}")


def pq_message(body):
    return DOMAIN + b"\x00" + body


def pq_mu(pk, message):
    """FIPS 204's mu for pure ML-DSA with an empty context: what KMS signs
    with MessageType EXTERNAL_MU (a list is longer than the 4,096 bytes KMS
    signs whole). The signature is the one of `message`."""
    tr = hashlib.shake_256(pk).digest(64)
    return hashlib.shake_256(tr + b"\x00\x00" + message).digest(64)


def openssl():
    """The `openssl` command (OPENSSL, or the one on PATH) when it is 3.5 or
    later (it has ML-DSA), else None."""
    exe = os.environ.get("OPENSSL") or "openssl"
    try:
        out = subprocess.run([exe, "version"], capture_output=True, text=True, timeout=30).stdout
    except (OSError, subprocess.SubprocessError):
        return None
    m = re.match(r"OpenSSL (\d+)\.(\d+)", out or "")
    return exe if m and (int(m.group(1)), int(m.group(2))) >= (3, 5) else None


def need_openssl():
    exe = openssl()
    if exe is None:
        die("the post-quantum co-signature needs OpenSSL 3.5 or later (ML-DSA): set OPENSSL or put it on PATH")
    return exe


def _openssl(*args):
    r = subprocess.run([need_openssl(), *args], capture_output=True, timeout=120)
    if r.returncode != 0:
        die(f"openssl {args[0]} failed: {r.stderr.decode(errors='replace').strip()}")


def pq_verify(pk, message, sig):
    """Whether `sig` is `pk`'s ML-DSA-87 signature of `message` (pure, empty
    context), by `openssl pkeyutl -verify -rawin`: an implementation other
    than the app's."""
    exe = need_openssl()
    with tempfile.TemporaryDirectory() as tmp:
        paths = [os.path.join(tmp, n) for n in ("pk.der", "m.bin", "s.bin")]
        for p, b in zip(paths, (PQ_SPKI_HEADER + pk, message, sig)):
            with open(p, "wb") as fh:
                fh.write(b)
        r = subprocess.run([exe, "pkeyutl", "-verify", "-pubin", "-inkey", paths[0], "-keyform", "DER", "-rawin",
                            "-in", paths[1], "-sigfile", paths[2]], capture_output=True, timeout=120)
    return r.returncode == 0


def pq_pinned_key():
    """The raw ML-DSA-87 public key the app pins, held to its SHA-256 and id."""
    try:
        with open(PQ_KEY_FILE, encoding="ascii") as fh:
            pk = bytes.fromhex(fh.read().strip())
    except (OSError, ValueError) as e:
        die(f"the pinned post-quantum key ({PQ_KEY_FILE}): {e}")
    if len(pk) != PQ_PK_LEN or hashlib.sha256(pk).hexdigest() != PQ_KEY_SHA256 or pq_key_id(pk) != PQ_KEY_ID:
        die("the pinned post-quantum key is not the key of alias/6529-desktop-releases-pq: refusing")
    return pk


def pq_test_key(tmp):
    """(private key file, raw public key) of the test key, made by OpenSSL
    in `tmp` from PQ_TEST_SEED. Never 6529's, never in KMS."""
    pem, spki = os.path.join(tmp, "pq-test.pem"), os.path.join(tmp, "pq-test.der")
    _openssl("genpkey", "-algorithm", "ML-DSA-87", "-pkeyopt", "hexseed:" + PQ_TEST_SEED.hex(), "-out", pem)
    _openssl("pkey", "-in", pem, "-pubout", "-outform", "DER", "-out", spki)
    with open(spki, "rb") as fh:
        der = fh.read()
    pk = der[len(PQ_SPKI_HEADER):]
    if not der.startswith(PQ_SPKI_HEADER) or len(pk) != PQ_PK_LEN or pq_key_id(pk) != PQ_TEST_KEY_ID:
        die("openssl made another test key than the app's vectors'")
    return pem, pk


def pq_sign_test(tmp, pem, data, mu=False):
    """The test key's deterministic ML-DSA-87 signature of `data` (or of a
    64-byte mu, as KMS signs with EXTERNAL_MU)."""
    m, s = os.path.join(tmp, "in.bin"), os.path.join(tmp, "sig.bin")
    with open(m, "wb") as fh:
        fh.write(data)
    _openssl("pkeyutl", "-sign", "-inkey", pem, "-rawin", "-in", m, "-out", s, "-pkeyopt", "deterministic:1",
             *(["-pkeyopt", "mu:1"] if mu else []))
    with open(s, "rb") as fh:
        return fh.read()


def pq_pinned(test_key):
    """(raw public key, key id) the co-signature in this run is made and
    checked with: the test key in a dry run or a rehearsal (OpenSSL makes
    it), else the pinned key."""
    if test_key or REHEARSAL_MODE:
        with tempfile.TemporaryDirectory() as tmp:
            return pq_test_key(tmp)[1], PQ_TEST_KEY_ID
    return pq_pinned_key(), PQ_KEY_ID


def pq_check(data, test_key):
    """The makers' check of the co-signature (the app requires its own from
    0.1.0-rc.6; `publish` requires one here): a list without the member
    passes; with it, the member is the one entry this tool writes, by the
    pinned (or test) key, and verifies. Returns the key id, or None without
    a member; dies otherwise."""
    try:
        body, array = pq_split(data)
    except ValueError as e:
        die(f"releases.json: {e}")
    if array is None:
        return None
    pk, kid = pq_pinned(test_key)
    try:
        entries = json.loads(array)
        (e,) = entries
        sig = base64.b64decode(e["signature"], validate=True)
        # As the app reads base64: canonical padding, no stray bits (Python
        # allows stray bits, so the bytes must encode back to the text).
        ok = (base64.b64encode(sig).decode() == e["signature"]
              and set(e) == {"algorithm", "key", "signature"} and e["algorithm"] == PQ_ALGORITHM
              and e["key"].lower() == kid and len(sig) == PQ_SIG_LEN and with_member(body, entries) == data)
    except (ValueError, TypeError, KeyError, AttributeError):
        ok = False
    if not ok:
        die(f"releases.json: the co-signature member is not one {PQ_ALGORITHM} entry by {kid} in this tool's form")
    if not pq_verify(pk, pq_message(body), sig):
        die(f"releases.json: the post-quantum co-signature does not verify with "
            f"{'the test key' if test_key or REHEARSAL_MODE else 'the pinned key'} {kid}")
    return kid

# ---------------------------------------------------------------- build --


def load(feed_dir):
    p = os.path.join(feed_dir, "releases.json")
    if not os.path.exists(p):
        return None
    with open(p, "rb") as fh:
        feed = json.loads(fh.read())
    # The co-signature belongs to that list only; a new list gets its own.
    feed.pop("pq_signatures", None)
    return feed


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


# The first release whose macOS app is universal. Intel builds install
# <...>_macos-universal.dmg and Apple silicon builds <...>_macos-arm64.dmg
# (src-tauri/src/updates/auto/policy.rs); packaging/release-signed.sh lists
# the one universal image under both names.
FIRST_UNIVERSAL = "0.1.0-rc.6"


def check_mac_names(version, files):
    """The two macOS names of a release: the universal image always with the
    arm64 name (Apple silicon builds up to 0.1.0-rc.5 install only that
    name); from FIRST_UNIVERSAL on, the arm64 name only with the universal
    image (else Intel Macs find no installer and stop updating); and both
    names the same bytes. A release without a disk image is not checked
    here."""
    by_name = {f["name"]: f for f in files}
    uni = by_name.get(f"6529-Desktop_{version}_macos-universal.dmg")
    arm = by_name.get(f"6529-Desktop_{version}_macos-arm64.dmg")
    if uni and not arm:
        die(f"6529-Desktop_{version}_macos-universal.dmg without 6529-Desktop_{version}_macos-arm64.dmg: "
            "Apple silicon builds up to 0.1.0-rc.5 install only that name (packaging/release-signed.sh copies it)")
    if arm and not uni and version_key(version) >= version_key(FIRST_UNIVERSAL):
        die(f"6529-Desktop_{version}_macos-arm64.dmg without 6529-Desktop_{version}_macos-universal.dmg: "
            f"from {FIRST_UNIVERSAL} on Intel Macs install only the universal image (build-macos.sh --arch universal)")
    if uni and arm and uni["sha256"] != arm["sha256"]:
        die(f"6529-Desktop_{version}_macos-arm64.dmg and _macos-universal.dmg differ: "
            "both names hold the one universal image")


def release_entry(release_dir, version, notes, channel, severity, reason, notes_url, date, test_key):
    """One release from its signed folder (packaging/release-signed.sh's
    $OUT): release.json gives the commit and the software ID (keccak-256 of
    its bytes) and must name this version (and, for a real list, the
    production identity, a clean checkout and no rehearsal); SHA256SUMS gives the files, each checked against
    the file here, and is listed itself."""
    with open(os.path.join(release_dir, "release.json"), "rb") as fh:
        manifest_bytes = fh.read()
    manifest = json.loads(manifest_bytes)
    if manifest.get("version") != version:
        die(f"release.json is version {manifest.get('version')!r}, not {version}")
    if not REHEARSAL_MODE:
        refuse_rehearsal_build(release_dir)
    if manifest.get("identity") != "production":
        if not test_key:
            die(f"release.json is a {manifest.get('identity')!r} build: only production builds are listed")
        print(f"DRY RUN: release.json is a {manifest.get('identity')!r} build (accepted for a dry run only)")
    for k, why in (("dry_run", "a rehearsal, not signed"), ("desktop_dirty", "built from uncommitted changes")):
        if manifest.get(k):
            if not test_key:
                die(f"release.json is {why} ({k}): only a signed release from a clean checkout is listed")
            print(f"DRY RUN: release.json is {why} (accepted for a dry run only)")
    commit = manifest.get("commit") or manifest.get("desktop_commit")
    if manifest.get("commit") and manifest.get("desktop_commit") and manifest["commit"] != manifest["desktop_commit"]:
        die("release.json's commit and desktop_commit differ")
    files = []
    with open(os.path.join(release_dir, "SHA256SUMS"), encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if not line:
                continue
            sha, name = line.split(None, 1)
            name = name.lstrip("*")
            parts = name.split("/")
            if "\\" in name or any(p in ("", ".", "..") or p.startswith(".") for p in parts):
                die(f"SHA256SUMS names {name!r}: a plain path inside the folder only")
            path = os.path.join(release_dir, *parts)
            actual = sha256_file(path)
            if actual != sha:
                die(f"{name}: SHA-256 {actual}, SHA256SUMS says {sha}")
            if len(parts) > 1:
                # A signed component inside an installer (signed-components/...):
                # checked here, published only through SHA256SUMS, not listed.
                continue
            if os.path.getsize(path) == 0:
                die(f"{name} is empty: the app refuses a list that names a file of 0 bytes")
            files.append({"name": name, "size": os.path.getsize(path), "sha256": sha})
    sums = os.path.join(release_dir, "SHA256SUMS")
    files.append({"name": "SHA256SUMS", "size": os.path.getsize(sums), "sha256": sha256_file(sums)})
    files.sort(key=lambda f: f["name"])
    if not any(f["name"] == "release.json" for f in files):
        die("SHA256SUMS does not list release.json")
    if not test_key and not REHEARSAL_MODE:
        # Use the very bytes that identify the release and the installers we just checked.
        manifest_hash = hashlib.sha256(manifest_bytes).hexdigest()
        if any(f["name"] == "release.json" and f["sha256"] != manifest_hash for f in files):
            die("release.json changed during verification")
        installers = [f for f in files if f["name"] not in ("release.json", "SHA256SUMS")]
        entry = json.dumps({"manifest": manifest_bytes.decode("utf-8"), "installers": installers}).encode()
        review = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "client_review.py")
        result = subprocess.run([sys.executable, "-IB", review, "--public", "--release"], input=entry)
        if result.returncode:
            die("Client review failed for this release")
    check_mac_names(version, files)
    return {
        "version": version,
        "channel": channel,
        "severity": None if severity == "normal" else severity,
        "reason": reason,
        "date": date,
        "commit": commit,
        "software_id": "0x" + keccak256(manifest_bytes).hex(),
        "notes": notes,
        "notes_url": notes_url or NOTES_URL.format(version=version),
        "files": files,
    }


def arg(args, flag, default=None):
    if flag in args:
        i = args.index(flag)
        if i + 1 >= len(args):
            die(f"{flag} needs a value")
        v = args[i + 1]
        del args[i:i + 2]
        return v
    return default


def flag(args, name):
    if name in args:
        args.remove(name)
        return True
    return False


def fit(feed):
    """Leaves out the oldest test releases, then the oldest stable ones,
    while the list with its co-signature member would be over 56 KiB; never
    the newest of a channel."""
    dropped = []
    while len(canonical(feed)) + PQ_MEMBER_BYTES > MAX_FEED_BYTES:
        rels = feed["releases"]
        newest = {}
        for r in rels:
            newest.setdefault(r["channel"], r["version"])
        pick = None
        for ch in ("test", "stable"):
            cands = [r for r in rels if r["channel"] == ch and newest[ch] != r["version"]]
            if cands:
                pick = cands[-1]
                break
        if pick is None:
            die("the list is over 56 KiB even with one release per channel")
        rels.remove(pick)
        dropped.append(pick["version"])
    return dropped


def cmd_add(args):
    if len(args) < 3:
        die("add FEED_DIR RELEASE_DIR VERSION --notes-file F")
    feed_dir, release_dir, version = args[0], args[1], args[2]
    rest = args[3:]
    test_key = flag(rest, "--test-key")
    defer_macos = flag(rest, "--defer-macos")
    manual_macos = flag(rest, "--manual-macos")
    if manual_macos and defer_macos:
        die("choose only one of --manual-macos and --defer-macos")
    notes_file = arg(rest, "--notes-file")
    channel = arg(rest, "--channel", "test")
    severity = arg(rest, "--severity", "normal")
    reason = arg(rest, "--reason")
    notes_url = arg(rest, "--notes-url")
    date = arg(rest, "--date", time.strftime("%Y-%m-%d", time.gmtime()))
    if rest:
        die(f"unknown arguments: {rest}")
    if not notes_file:
        die("--notes-file FILE: what changed, plain text, at most 1,000 characters")
    if channel not in ("test", "stable"):
        die(f"--channel {channel}: test or stable")
    if severity not in ("normal", "urgent"):
        die(f"--severity {severity}: normal or urgent")
    try:
        version_key(version)
    except ValueError as e:
        die(str(e))
    refuse_mixing(feed_dir, test_key)
    with open(notes_file, encoding="utf-8") as fh:
        notes = fh.read().strip().replace("\r\n", "\n")
    entry = release_entry(release_dir, version, notes, channel, severity, reason, notes_url, date, test_key)
    # Check both physical images before deciding which names the signed
    # list advertises. The rc.4 updater can select only the arm64 alias.
    if manual_macos or defer_macos:
        names = {f["name"] for f in entry["files"]}
        mode = "--manual-macos" if manual_macos else "--defer-macos"
        if f"6529-Desktop_{version}_windows-x64-setup.exe" not in names:
            die(f"{mode} needs a Windows installer for this release")
        universal = f"6529-Desktop_{version}_macos-universal.dmg"
        if manual_macos and universal not in names:
            die("--manual-macos needs a universal Mac image")
        entry["files"] = [f for f in entry["files"] if not f["name"].endswith(".dmg")
                          or (manual_macos and f["name"] == universal)]
        print(f"{version}: {mode}, no automatic update for legacy Macs")
    elif not test_key and any(f["name"].endswith("_macos-arm64.dmg") for f in entry["files"]):
        die("choose --manual-macos or --defer-macos to protect older Macs")
    feed = load(feed_dir) or {"format": 1, "sequence": 0, "published": "", "download_page": DOWNLOAD_PAGE,
                              "releases": []}
    if is_unsafe(feed, version):
        die(f"the list names {version} unsafe: `set --safe {version}` first if it is listed again on purpose")
    feed["releases"] = [r for r in feed["releases"] if r["version"] != version] + [entry]
    write_next(feed_dir, feed)
    print(f"{version}: software ID {entry['software_id']}, commit {entry['commit'][:7]}, {len(entry['files'])} files")


def refuse_rehearsal_build(release_dir):
    """Check every file in SHA256SUMS for the rehearsal mark and key ID,
    including signed components. A marker can span two chunks."""
    key_id = PQ_TEST_KEY_ID.encode("ascii")
    overlap = max(len(REHEARSAL_MARK), len(key_id)) - 1
    with open(os.path.join(release_dir, "SHA256SUMS"), encoding="utf-8") as fh:
        names = [line.split(None, 1)[1].strip().lstrip("*") for line in fh if line.strip()]
    for name in names:
        path = os.path.join(release_dir, *name.split("/"))
        tail = b""
        with open(path, "rb") as f:
            for chunk in iter(lambda: f.read(1 << 20), b""):
                block = tail + chunk
                if REHEARSAL_MARK in block:
                    die(f"{name} is a rehearsal build (it holds the rehearsal mark): never listed for production")
                if key_id in block:
                    die(f"{name} holds the rehearsal key ID: never listed for production")
                tail = block[-overlap:]


def keep_appimages(prev, feed):
    """Linux checks the running AppImage against its record before updating.
    Recovery also needs the previous AppImage's exact record."""
    now = {r["version"]: r for r in feed["releases"]}
    for release in prev["releases"]:
        version = release["version"]
        if version not in now:
            continue
        files = {f["name"]: f for f in now[version]["files"]}
        for old in release["files"]:
            name = old["name"]
            if not name.endswith(".AppImage"):
                continue
            new = files.get(name)
            if new is None or new["size"] != old["size"] or new["sha256"] != old["sha256"]:
                die(f"Keep the original AppImage record for {version}, including the size and SHA-256 of {name}")


def keep_go_back(prev, feed, withdrawn=()):
    """Retained releases keep their installers. The newest release stays
    unless the publisher withdraws it."""
    if not prev:
        return
    now = {r["version"]: r for r in feed["releases"]}
    newest = prev["releases"][0]["version"] if prev["releases"] else None
    if newest and newest not in now and newest not in withdrawn:
        die(f"the new list drops {newest}, the release running computers may go back to; withdraw it explicitly")
    keep_appimages(prev, feed)
    for r in prev["releases"]:
        if r["version"] not in now:
            continue
        had = {f["name"] for f in r["files"] if f["name"].endswith(("-setup.exe", ".dmg"))}
        has = {f["name"] for f in now[r["version"]]["files"]}
        lost = sorted(had - has)
        if lost:
            die(f"{r['version']} loses {', '.join(lost)}: going back to it needs it")


def newest_offered(feed):
    """The newest release each channel's builds are offered, as the app picks
    it (src-tauri/src/updates/auto/policy.rs offered_on: a stable build sees
    stable releases, a test build sees stable and test ones), for every
    channel the list has a release on: {channel: version}."""
    out = {}
    for ch in sorted({r["channel"] for r in feed["releases"]}):
        seen = [r["version"] for r in feed["releases"] if r["channel"] in ("stable", ch)]
        if seen:
            out[ch] = max(seen, key=version_key)
    return out


def is_unsafe(feed, version):
    """Whether the list names `version` in unsafe_versions (by SemVer order)."""
    k = version_key(version)
    return any(version_key(u["version"]) == k for u in feed.get("unsafe_versions") or [])


def list_guard(feed):
    """Rules a list this tool writes keeps beyond the app's (every command):
    min_supported is never above the newest release a channel offers, so no
    build is told to update with nothing it may install."""
    ms = feed.get("min_supported")
    if ms is None:
        return
    offered = newest_offered(feed)
    if not offered:
        die(f"min_supported {ms} with no release listed: there is nothing to update to")
    for ch, v in offered.items():
        if version_key(v) < version_key(ms):
            die(f"min_supported {ms} is above {v}, the newest release the {ch} channel offers: builds there would "
                f"be told to update with nothing to install (list a release at or above {ms} first, or lower it)")


def args_all(args, flag_name):
    """Every value of a repeatable flag, removed from args."""
    out = []
    while flag_name in args:
        out.append(arg(args, flag_name))
    return out


def cmd_set(args):
    """The list-wide fields the app acts on, with the validator's command
    and field names (its releases_feed.py set):

        set FEED_DIR [--min-supported V] [--deadline YYYY-MM-DDTHH:MM:SSZ]
            [--deadline-reason TEXT] [--clear-deadline] [--unsafe V=REASON]...
            [--safe V]... [--allow-newest-unsafe] [--test-key]

    --clear-deadline removes min_supported, deadline and deadline_reason
    (before the new values apply, as the validator's). --unsafe adds or
    replaces an entry; --safe removes one. Checks beyond the validator's
    tool: a version may not be named by --unsafe and --safe at once; --safe
    names a marked version; a new deadline is in the future and needs
    min_supported; deadline_reason needs a deadline; min_supported is never
    above the newest release a channel offers (list_guard); marking the
    newest release a channel offers unsafe stops automatic updates on that
    channel (the app does not fall back to an older one), so it needs
    --allow-newest-unsafe; nothing changing is refused. Prints every change
    before the list is written."""
    rest = list(args)
    test_key = flag(rest, "--test-key")
    allow_newest = flag(rest, "--allow-newest-unsafe")
    clear = flag(rest, "--clear-deadline")
    if not rest or rest[0].startswith("--"):
        die("set FEED_DIR [--min-supported V] [--deadline T --deadline-reason TEXT] [--clear-deadline] "
            "[--unsafe V=REASON]... [--safe V]... [--allow-newest-unsafe]")
    feed_dir = rest.pop(0)
    ms, dl, why = arg(rest, "--min-supported"), arg(rest, "--deadline"), arg(rest, "--deadline-reason")
    marks, unmarks = args_all(rest, "--unsafe"), args_all(rest, "--safe")
    if rest:
        die(f"unknown arguments: {rest} (each of --min-supported, --deadline, --deadline-reason once)")
    refuse_mixing(feed_dir, test_key)
    feed = held_list(feed_dir, test_key)
    old = json.loads(json.dumps(feed))

    def valid_version(v, what):
        try:
            check_version_kind(v, what)
        except AssertionError as e:
            die(str(e))

    if ms is not None:
        valid_version(ms, "--min-supported")
    if dl is not None:
        t = parse_utc(dl)
        if t is None:
            die(f"--deadline {dl!r}: YYYY-MM-DDTHH:MM:SSZ, a real UTC time")
        if t <= time.time():
            die(f"--deadline {dl} is not in the future")
    if why is not None and not (why.strip() and plain(why, 300)):
        die("--deadline-reason: one line of at most 300 characters")
    parsed = []
    for m in marks:
        v, eq, reason = m.partition("=")
        if not eq:
            die(f"--unsafe {m!r}: VERSION=REASON")
        valid_version(v, "--unsafe")
        if not (reason.strip() and plain(reason, 300)):
            die(f"--unsafe {v}: the reason is one line of at most 300 characters (the app shows it)")
        parsed.append((v, reason))
    for v in unmarks:
        valid_version(v, "--safe")
        if any(version_key(v) == version_key(p) for p, _ in parsed):
            die(f"{v} is named by --unsafe and --safe at once")
        if not is_unsafe(feed, v):
            die(f"--safe {v}: the list does not name {v} unsafe")

    if clear:
        for k in ("min_supported", "deadline", "deadline_reason"):
            feed.pop(k, None)
    if ms is not None:
        feed["min_supported"] = ms
    if dl is not None:
        feed["deadline"] = dl
    if why is not None:
        feed["deadline_reason"] = why
    unsafe = list(feed.get("unsafe_versions") or [])
    listed = {r["version"] for r in feed["releases"]}
    for v, reason in parsed:
        unsafe = [u for u in unsafe if version_key(u["version"]) != version_key(v)] + [{"version": v, "reason": reason}]
        if v not in listed:
            print(f"note: {v} is not in the list (withdrawn or never listed); builds running it are told all the same")
    for v in unmarks:
        unsafe = [u for u in unsafe if version_key(u["version"]) != version_key(v)]
    if unsafe:
        feed["unsafe_versions"] = unsafe
    else:
        feed.pop("unsafe_versions", None)

    if feed.get("deadline_reason") is not None and feed.get("deadline") is None:
        die("a deadline_reason needs a deadline")
    if feed.get("deadline") is not None and feed.get("min_supported") is None:
        die("a deadline needs min_supported (--min-supported V)")
    for ch, v in newest_offered(feed).items():
        if is_unsafe(feed, v) and not is_unsafe(old, v) and not allow_newest:
            die(f"{v} is the newest release the {ch} channel offers: marked unsafe, automatic updates on {ch} stop "
                f"until a newer release is listed (the app never falls back to an older one). Pass "
                f"--allow-newest-unsafe to do that on purpose (the brake), or list the fix first")
    keys = ("min_supported", "deadline", "deadline_reason")
    changes = [f"{k}: {old.get(k) or '(none)'} -> {feed.get(k) or '(none)'}" for k in keys if old.get(k) != feed.get(k)]
    before_u = {u["version"]: u["reason"] for u in old.get("unsafe_versions") or []}
    after_u = {u["version"]: u["reason"] for u in feed.get("unsafe_versions") or []}
    for v in sorted(set(before_u) | set(after_u), key=version_key):
        if v not in after_u:
            changes.append(f"unsafe_versions: - {v} (safe again)")
        elif before_u.get(v) != after_u[v]:
            changes.append(f"unsafe_versions: + {v}: {after_u[v]}")
    if not changes:
        die("nothing changes")
    list_guard(feed)
    print("changes:")
    for c in changes:
        print(f"  {c}")
    for ch, v in newest_offered(feed).items():
        state = "UNSAFE: nothing installs on this channel until a newer release is listed" if is_unsafe(feed, v) else "installable"
        print(f"  the {ch} channel offers {v} ({state})")
    write_next(feed_dir, feed)


def rehearsal_floor():
    """The highest rehearsal sequence on record (REHEARSAL_FEED_DIR's list),
    which every production list must exceed; 0 without one."""
    d = os.environ.get("REHEARSAL_FEED_DIR")
    if not d:
        return 0
    try:
        with open(os.path.join(d, "releases.json"), "rb") as fh:
            return int(json.loads(fh.read())["sequence"])
    except (OSError, ValueError, KeyError, TypeError):
        die(f"REHEARSAL_FEED_DIR={d}: no readable rehearsal list there")


def write_next(feed_dir, feed, withdrawn=()):
    """A new sequence (the time, or one more than the list's), `published`
    now, newest first, the 56 KiB fit, the rules: FEED_DIR/releases.json.next."""
    prev = load(feed_dir)
    now = int(time.time())
    feed["sequence"] = max(now, feed.get("sequence", 0) + 1)
    if not REHEARSAL_MODE:
        floor = rehearsal_floor()
        if feed["sequence"] <= floor:
            die(f"sequence {feed['sequence']} is not above the rehearsal sequence {floor}")
    feed["published"] = utc(now)
    feed["releases"].sort(key=lambda r: version_key(r["version"]), reverse=True)
    dropped = fit(feed)
    try:
        check(feed)
    except AssertionError as e:
        die(f"the list breaks a rule: {e}")
    list_guard(feed)
    if not REHEARSAL_MODE:
        keep_go_back(prev, feed, withdrawn)
    data = canonical(feed)
    with open(os.path.join(feed_dir, "releases.json.next"), "wb") as fh:
        fh.write(data)
    for v in dropped:
        print(f"left out of the list (over 56 KiB): {v}")
    print(f"releases.json.next: sequence {feed['sequence']}, {len(feed['releases'])} releases, {len(data)} bytes")


def held_list(feed_dir, test_key):
    """The signed list in FEED_DIR, verified, as a dict."""
    with open(os.path.join(feed_dir, "releases.json"), "rb") as fh:
        data = fh.read()
    with open(os.path.join(feed_dir, "releases.json.sig"), "rb") as fh:
        sig = fh.read()
    return verify_pair(data, sig, test_key)


def cmd_resign(args):
    """The 30-day re-signature: the same list with a new sequence and
    `published`, nothing else."""
    rest = list(args)
    test_key = flag(rest, "--test-key")
    if len(rest) != 1:
        die("resign FEED_DIR [--test-key]")
    feed_dir = rest[0]
    refuse_mixing(feed_dir, test_key)
    feed = held_list(feed_dir, test_key)
    before = [json.dumps(r, sort_keys=True) for r in feed["releases"]]
    write_next(feed_dir, feed)
    assert [json.dumps(r, sort_keys=True) for r in feed["releases"]] == before, "resign changed a release"


def cmd_withdraw(args):
    """A superseding list without VERSION (a new sequence): apps that hold the
    old list take this one, because it is newer; deleting the bundle would
    not reach an app that already holds the old list."""
    rest = list(args)
    test_key = flag(rest, "--test-key")
    if len(rest) != 2:
        die("withdraw FEED_DIR VERSION [--test-key]")
    feed_dir, version = rest
    refuse_mixing(feed_dir, test_key)
    feed = held_list(feed_dir, test_key)
    kept = [r for r in feed["releases"] if r["version"] != version]
    if len(kept) == len(feed["releases"]):
        die(f"the list has no {version}")
    feed["releases"] = kept
    write_next(feed_dir, feed, withdrawn=(version,))
    print(f"withdrawn: {version}; {len(kept)} releases left")


def cmd_newest(args):
    """The newest version in FEED_DIR's list (what --sign-for-release must
    repeat for resign), or nothing. Not verified here: resign verifies."""
    feed = load(args[0])
    if feed and feed.get("releases"):
        print(feed["releases"][0]["version"])


def cmd_sequence(args):
    """The sequence of a list file (0 when the file is empty or missing)."""
    try:
        with open(args[0], "rb") as fh:
            print(json.loads(fh.read())["sequence"])
    except (OSError, ValueError, KeyError, TypeError):
        print(0)


LEDGER = "published.log"


def ledger_input(args):
    """Use the operator's ledger with a snapshot of the pair being published."""
    if len(args) not in (1, 2):
        die("expected FEED_DIR [SNAPSHOT_DIR]")
    with open(os.path.join(args[-1], "releases.json"), "rb") as fh:
        data = fh.read()
    return os.path.join(args[0], LEDGER), json.loads(data)["sequence"], hashlib.sha256(data).hexdigest()


def cmd_ledger_check(args):
    """ledger-check FEED_DIR [SNAPSHOT_DIR]: no rollback or reused sequence
    with other bytes (FEED_DIR/published.log: "<sequence> <sha256>" lines)."""
    ledger, seq, sha = ledger_input(args)
    try:
        with open(ledger, encoding="utf-8") as fh:
            lines = [l.split() for l in fh if l.strip()]
    except FileNotFoundError:
        lines = []
    for parts in lines:
        if len(parts) < 2 or not parts[0].isdigit():
            die("cannot read the publication ledger")
        if int(parts[0]) > seq:
            die(f"sequence {seq} is older than published sequence {parts[0]}: refusing")
        if int(parts[0]) == seq and parts[1] != sha:
            die(f"sequence {seq} was already published with other bytes ({parts[1][:12]}...): refusing")
    print(f"ledger ok: sequence {seq}")


def cmd_ledger_add(args):
    """ledger-add FEED_DIR [SNAPSHOT_DIR]: record the signed list as published."""
    ledger, seq, sha = ledger_input(args)
    with open(ledger, "a", encoding="utf-8") as fh:
        fh.write(f"{seq} {sha} {utc(int(time.time()))}\n")


def cmd_clock_check(args):
    """clock-check HTTP_DATE: this computer's clock is within 5 minutes of a
    trusted server's Date header (the sequence and `published` are the
    signing time)."""
    import email.utils
    try:
        their = email.utils.parsedate_to_datetime(" ".join(args)).timestamp()
    except (TypeError, ValueError):
        die("no usable Date from the time source")
    off = int(time.time() - their)
    if abs(off) > 300:
        die(f"this computer's clock is {off} s off the time source: fix it before signing")
    print(f"clock ok ({off:+d} s)")


def cmd_next_sha256(args):
    """The SHA-256 of FEED_DIR/releases.json.next without a co-signature
    member: what `sign` must be told (--expect-sha256) so it signs exactly
    the list a person read. A co-signature left by a try that stopped
    before the signature does not change it."""
    with open(os.path.join(args[0], "releases.json.next"), "rb") as fh:
        print(hashlib.sha256(without_member(fh.read())).hexdigest())


def cmd_next_newest(args):
    """The newest version in FEED_DIR/releases.json.next."""
    with open(os.path.join(args[0], "releases.json.next"), "rb") as fh:
        rels = json.loads(fh.read())["releases"]
    if rels:
        print(rels[0]["version"])


def cmd_summary(args):
    """A person's summary of a list file."""
    path = args[0]
    with open(path, "rb") as fh:
        data = fh.read()
    feed = json.loads(data)
    published = feed["published"]
    t = calendar.timegm(time.strptime(published, "%Y-%m-%dT%H:%M:%SZ"))
    out = [
        f"file: {os.path.basename(path)}, {len(data)} bytes, SHA-256 {hashlib.sha256(data).hexdigest()}",
        f"digest KMS signs: SHA-256(\"{DOMAIN.decode()}\" || 0x00 || list) = {digest(data).hex()}",
        f"format {feed['format']}, sequence {feed['sequence']}",
        f"published {published}",
        f"stale after (the app stops saying \"up to date\" on it): {utc(t + 90 * 86400)} (90 days)",
        f"re-sign by: {utc(t + RESIGN_DAYS * 86400)} ({RESIGN_DAYS} days; packaging/releases-feed.sh resign;"
        f" the app installs nothing from a list over {INSTALL_FRESH_DAYS} days old)",
        f"download_page {feed.get('download_page')}",
        f"min_supported {feed.get('min_supported') or '(none)'}"
        + (" (builds below it show \"urgent update\" and are refused going back below it)" if feed.get("min_supported") else ""),
        f"deadline {feed.get('deadline') or '(none)'}" + (f": {feed['deadline_reason']}" if feed.get("deadline_reason") else ""),
    ]
    unsafe = feed.get("unsafe_versions") or []
    if unsafe:
        out.append("unsafe_versions (builds running one show \"Needs you\"; none is installed or gone back to):")
        out += [f"  {u['version']}: {u['reason']}" for u in unsafe]
    else:
        out.append("unsafe_versions (none)")
    for ch, v in newest_offered(feed).items():
        state = "UNSAFE: nothing installs on this channel" if is_unsafe(feed, v) else "installable"
        out.append(f"the {ch} channel offers {v} ({state})")
    out.append("")
    for r in feed["releases"]:
        out += [
            f"release {r['version']}" + (" (UNSAFE)" if is_unsafe(feed, r["version"]) else ""),
            f"  channel {r['channel']}, severity {r.get('severity') or 'normal'}, date {r['date']}",
            f"  commit {r['commit']}",
            f"  software_id {r['software_id']} (keccak-256 of release.json)",
            f"  notes_url {r.get('notes_url')}",
            "  notes:",
        ]
        out += [f"    {line}" for line in r["notes"].split("\n")]
        out.append("  files:")
        for f in r["files"]:
            out.append(f"    {f['name']}  {f['size']:,} bytes  sha256 {f['sha256']}")
    print("\n".join(out))


def cmd_release_files(args):
    """release-files RELEASE_DIR: the folder's own files SHA256SUMS lists,
    and SHA256SUMS itself, each checked: `<sha256> <size> <name>` lines.
    What `upload-release` puts in the bucket (signed components inside the
    installers are not)."""
    release_dir = args[0]
    lines = []
    with open(os.path.join(release_dir, "SHA256SUMS"), encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if not line:
                continue
            sha, name = line.split(None, 1)
            name = name.lstrip("*")
            if "/" in name:
                continue
            if "\\" in name or name.startswith(".") or not re.fullmatch(r"[A-Za-z0-9._+-]{1,128}", name):
                die(f"SHA256SUMS names {name!r}")
            path = os.path.join(release_dir, name)
            if sha256_file(path) != sha:
                die(f"{name} does not match SHA256SUMS")
            lines.append(f"{sha} {os.path.getsize(path)} {name}")
    sums = os.path.join(release_dir, "SHA256SUMS")
    lines.append(f"{sha256_file(sums)} {os.path.getsize(sums)} SHA256SUMS")
    print("\n".join(lines))

# --------------------------------------------------------------- bundle --
# The website reads one object, feed/releases.bundle.json, and serves its two
# parts as /desktop/releases.json and /desktop/releases.json.sig (website
# repository, ops/docs/developer/desktop-release-list.md).

BUNDLE_VERSION = 1
MAX_SIG_BYTES = 1024
_B64 = re.compile(r"^[A-Za-z0-9+/]*={0,2}$")


def bundle_bytes(data, sig):
    return json.dumps({"version": BUNDLE_VERSION, "list": base64.b64encode(data).decode("ascii"),
                       "signature": base64.b64encode(sig).decode("ascii")},
                      separators=(",", ":")).encode("ascii")


def _part(value, limit, what):
    if (not isinstance(value, str) or not value or len(value) % 4 or not _B64.match(value)
            or len(value) > -(-limit // 3) * 4):
        die(f"the bundle's {what} is not canonical base64 of 1 to {limit} bytes")
    raw = base64.b64decode(value, validate=True)
    if not 1 <= len(raw) <= limit or base64.b64encode(raw).decode("ascii") != value:
        die(f"the bundle's {what} is not canonical base64 of 1 to {limit} bytes")
    return raw


def parse_bundle(blob):
    """(list, signature) as the website reads them, or die."""
    try:
        obj = json.loads(blob.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        die("the bundle is not UTF-8 JSON")
    if not isinstance(obj, dict) or set(obj) != {"version", "list", "signature"}:
        die("the bundle does not hold exactly version, list and signature")
    if obj["version"] != BUNDLE_VERSION or isinstance(obj["version"], bool):
        die("the bundle's version is not 1")
    return _part(obj["list"], MAX_FEED_BYTES, "list"), _part(obj["signature"], MAX_SIG_BYTES, "signature")


def pair_id(data, sig):
    """The website's X-Release-List-Pair: the first 32 hex digits of
    SHA-256(<list length> "\\n" list signature)."""
    return hashlib.sha256(str(len(data)).encode() + b"\n" + data + sig).hexdigest()[:32]


def cmd_bundle(args):
    """FEED_DIR/releases.bundle.json from the signed pair, written only after
    the pair verifies and the bundle decodes back to the exact bytes."""
    rest = list(args)
    test_key = flag(rest, "--test-key")
    feed_dir = rest[0]
    with open(os.path.join(feed_dir, "releases.json"), "rb") as fh:
        data = fh.read()
    with open(os.path.join(feed_dir, "releases.json.sig"), "rb") as fh:
        sig = fh.read()
    if not 1 <= len(sig) <= MAX_SIG_BYTES:
        die("releases.json.sig is not 1 to 1,024 bytes")
    verify_pair(data, sig, test_key)
    blob = bundle_bytes(data, sig)
    if parse_bundle(blob) != (data, sig):
        die("the bundle does not decode to the exact list and signature: nothing written")
    tmp = os.path.join(feed_dir, "releases.bundle.json.next")
    with open(tmp, "wb") as fh:
        fh.write(blob)
    os.replace(tmp, os.path.join(feed_dir, "releases.bundle.json"))
    print(f"releases.bundle.json: {len(blob)} bytes, pair {pair_id(data, sig)}")


def cmd_check_bundle(args):
    """A bundle file as the website would read it, verified under the pinned
    (or TEST) key; prints its pair id. With --require-pq (a real or a
    rehearsal publish), a list without the post-quantum co-signature is
    refused: no list goes out with the ECDSA signature alone, which apps
    from 0.1.0-rc.6 refuse."""
    rest = list(args)
    test_key = flag(rest, "--test-key")
    require_pq = flag(rest, "--require-pq")
    pair_dir = arg(rest, "--match-pair")
    if len(rest) != 1:
        die("check-bundle FILE [--test-key] [--require-pq] [--match-pair DIR]")
    with open(rest[0], "rb") as fh:
        data, sig = parse_bundle(fh.read())
    feed = verify_pair(data, sig, test_key, require_pq=require_pq)
    if pair_dir is not None:
        for name, expected in (("releases.json", data), ("releases.json.sig", sig)):
            with open(os.path.join(pair_dir, name), "rb") as fh:
                if fh.read() != expected:
                    die(f"{name} does not match the signed bundle: refusing")
    print(f"bundle ok: sequence {feed['sequence']}, pair {pair_id(data, sig)}")


def cmd_check_transition(args):
    """Verify the served pair before comparing sequences. The first dual
    signature on a legacy list must preserve its releases and policy."""
    rest = list(args)
    test_key = flag(rest, "--test-key")
    if len(rest) != 2:
        die("check-transition FILE CURRENT_DIR [--test-key]")
    with open(rest[0], "rb") as fh:
        data, sig = parse_bundle(fh.read())
    new = verify_pair(data, sig, test_key)
    if pq_split(data)[1] is None:
        die("the new list has no post-quantum co-signature")
    with open(os.path.join(rest[1], "releases.json"), "rb") as fh:
        current = fh.read()
    with open(os.path.join(rest[1], "releases.json.sig"), "rb") as fh:
        old = verify_pair(current, fh.read(), test_key)
    if new["sequence"] <= old["sequence"]:
        die(f"sequence {new['sequence']} is not newer than the served sequence {old['sequence']}")
    if not REHEARSAL_MODE and pq_split(current)[1] is None:
        def content(feed):
            return {k: v for k, v in feed.items() if k not in ("sequence", "published")}
        if content(old) != content(new):
            die("the served list has no post-quantum co-signature: re-sign it unchanged first")
    if not REHEARSAL_MODE:
        keep_appimages(old, new)
    print(f"verified transition: sequence {old['sequence']} -> {new['sequence']}")


def cmd_served_check(args):
    """Check that both responses match the bundle and verify its signatures."""
    rest = list(args)
    test_key = flag(rest, "--test-key")
    require_pq = flag(rest, "--require-pq")
    if len(rest) != 5:
        die("served-check LIST SIG LIST_PAIR SIG_PAIR BUNDLE [--test-key] [--require-pq]")
    with open(rest[0], "rb") as fh:
        got_list = fh.read()
    with open(rest[1], "rb") as fh:
        got_sig = fh.read()
    with open(rest[4], "rb") as fh:
        data, sig = parse_bundle(fh.read())
    want = pair_id(data, sig)
    if rest[2] != rest[3]:
        die(f"the two answers name different pairs ({rest[2] or 'none'}, {rest[3] or 'none'})")
    if rest[2] != want:
        die(f"the site serves pair {rest[2] or 'none'}, the bundle is {want}")
    if got_list != data or got_sig != sig:
        die("the site's bytes are not the bundle's")
    verify_pair(got_list, got_sig, test_key, require_pq=require_pq)
    result = "both signatures verified" if require_pq else "signature verified"
    print(f"served: pair {want}, byte for byte, {result}")


def cmd_digest(args):
    feed_dir = args[0]
    with open(os.path.join(feed_dir, "releases.json.next"), "rb") as fh:
        d = digest(fh.read())
    with open(os.path.join(feed_dir, "digest.bin"), "wb") as fh:
        fh.write(d)
    print(d.hex())


def cmd_sign_test(args):
    with open(os.path.join(args[0], "digest.bin"), "rb") as fh:
        d = fh.read()
    print(base64.b64encode(ecdsa_sign(TEST_SECRET, d)).decode())


def sig_file(address, r, s):
    return (json.dumps({"format": 1, "algorithm": "ecdsa-secp256k1-sha256", "key": address,
                        "signature": "0x" + r.to_bytes(32, "big").hex() + s.to_bytes(32, "big").hex()},
                       separators=(",", ":")) + "\n").encode()


def cmd_attach(args):
    rest = list(args)
    test_key = flag(rest, "--test-key")
    feed_dir, der_b64 = rest[0], rest[1]
    pub, address = pinned(test_key)
    with open(os.path.join(feed_dir, "releases.json.next"), "rb") as fh:
        data = fh.read()
    try:
        r, s = der_to_rs(base64.b64decode(der_b64, validate=True))
    except ValueError as e:
        die(f"the signature is not DER: {e}")
    if s > N // 2:
        s = N - s
    if not ecdsa_verify(pub, digest(data), r, s):
        die(f"the signature does not verify with {'the TEST key' if test_key else 'the pinned release key'}: "
            "nothing written")
    tmp = os.path.join(feed_dir, "releases.json.sig.next")
    with open(tmp, "wb") as fh:
        fh.write(sig_file(address, r, s))
    os.replace(tmp, os.path.join(feed_dir, "releases.json.sig"))
    os.replace(os.path.join(feed_dir, "releases.json.next"), os.path.join(feed_dir, "releases.json"))
    os.remove(os.path.join(feed_dir, "digest.bin"))
    print("signed: releases.json and releases.json.sig" + (" (TEST key)" if test_key else ""))


def cmd_verify(args):
    rest = list(args)
    test_key = flag(rest, "--test-key")
    feed = held_list(rest[0], test_key)
    _, address = pinned(test_key)
    print(f"verified: sequence {feed['sequence']}, published {feed['published']}, "
          f"{len(feed['releases'])} releases, signed by {address}{' (TEST key)' if test_key else ''}")
    with open(os.path.join(rest[0], "releases.json"), "rb") as fh:
        cosigned = pq_split(fh.read())[1] is not None
    kid = PQ_TEST_KEY_ID + " (test key)" if test_key or REHEARSAL_MODE else PQ_KEY_ID
    print(f"  post-quantum co-signature: {'verified, key ' + kid if cosigned else 'none'}")
    for r in feed["releases"]:
        print(f"  {r['version']} ({r['channel']}{', ' + r['severity'] if r.get('severity') else ''}, {r['date']}): "
              f"software ID {r['software_id'][:10]}..., {len(r['files'])} files")


def verify_pair(data, sig_bytes, test_key, *, require_pq=False):
    """The list as a dict, without its co-signature member, after its
    signature verified under the pinned (or TEST) key, its rules, its
    canonical form (the member cut out) and its co-signature, if any
    (pq_check); or die."""
    pub, address = pinned(test_key)
    try:
        sig = json.loads(sig_bytes)
    except ValueError:
        die("releases.json.sig is not JSON")
    if not isinstance(sig, dict):
        die("releases.json.sig is not an object")
    if not (sig.get("format") == 1 and sig.get("algorithm") == "ecdsa-secp256k1-sha256"):
        die(f"releases.json.sig: format {sig.get('format')!r}, algorithm {sig.get('algorithm')!r}")
    if str(sig.get("key", "")).lower() != address.lower():
        die(f"releases.json.sig names {sig.get('key')}, not {address}")
    if not re.fullmatch(r"0x[0-9a-fA-F]{128}", str(sig.get("signature", ""))):
        die("releases.json.sig: a signature is 0x and 128 hex digits")
    raw = bytes.fromhex(sig["signature"][2:])
    r, s = int.from_bytes(raw[:32], "big"), int.from_bytes(raw[32:], "big")
    if s > N // 2 or not ecdsa_verify(pub, digest(data), r, s):
        die("releases.json.sig does not verify")
    if len(data) > MAX_FEED_BYTES:
        die("releases.json is over 56 KiB")
    feed = json.loads(data)
    feed.pop("pq_signatures", None)
    try:
        check(feed)
    except AssertionError as e:
        die(f"the list breaks a rule: {e}")
    if canonical(feed) != without_member(data):
        die("releases.json is not in canonical form")
    if pq_check(data, test_key) is None and require_pq:
        die("the list has no post-quantum co-signature: sign it again before publishing")
    return feed


def cmd_spki_matches(args):
    der = base64.b64decode("".join(args[0].split()), validate=True)
    if der[-65:] != bytes.fromhex(KEY_HEX):
        die("the KMS key's public key is not the pinned release key: refusing")
    print("the KMS public key is the pinned release key")


def cmd_pq_spki_matches(args):
    """pq-spki-matches B64: the second KMS key's SubjectPublicKeyInfo (base64,
    as `kms get-public-key` gives it) is the pinned ML-DSA-87 key, whole."""
    try:
        der = base64.b64decode("".join(args[0].split()), validate=True)
    except (IndexError, ValueError):
        die("no public key from KMS")
    if der != PQ_SPKI_HEADER + pq_pinned_key():
        die("the KMS key's public key is not the pinned post-quantum key: refusing")
    print("the KMS public key is the pinned post-quantum key")


def cmd_pq_mu(args):
    """pq-mu FEED_DIR: writes FEED_DIR/pq-mu.bin, the 64-byte mu of the pinned
    key over DOMAIN || 0x00 || releases.json.next without a member, which KMS
    signs (MessageType EXTERNAL_MU), and prints it in hex."""
    feed_dir = args[0]
    with open(os.path.join(feed_dir, "releases.json.next"), "rb") as fh:
        body = without_member(fh.read())
    mu = pq_mu(pq_pinned_key(), pq_message(body))
    with open(os.path.join(feed_dir, "pq-mu.bin"), "wb") as fh:
        fh.write(mu)
    print(mu.hex())


def cmd_pq_attach(args):
    """pq-attach FEED_DIR SIG_B64 [--test-key]: checks the co-signature (base64)
    with OpenSSL against the pinned (or test) key over the list without a
    member, puts it last in releases.json.next, and checks the 56 KiB cap.
    Nothing is written unless all of that holds."""
    rest = list(args)
    test_key = flag(rest, "--test-key")
    if len(rest) != 2:
        die("pq-attach FEED_DIR SIG_B64 [--test-key]")
    feed_dir, sig_b64 = rest
    path = os.path.join(feed_dir, "releases.json.next")
    with open(path, "rb") as fh:
        body = without_member(fh.read())
    pk, kid = pq_pinned(test_key)
    try:
        sig = base64.b64decode("".join(sig_b64.split()), validate=True)
    except ValueError:
        sig = b""
    if len(sig) != PQ_SIG_LEN:
        die(f"the co-signature is not {PQ_SIG_LEN} bytes of base64: nothing written")
    which = "the test key" if test_key or REHEARSAL_MODE else "the pinned post-quantum key"
    if not pq_verify(pk, pq_message(body), sig):
        die(f"the co-signature does not verify with {which} {kid}: nothing written")
    data = with_member(body, [pq_entry(kid, sig)])
    if len(data) > MAX_FEED_BYTES:
        die(f"with its co-signature the list is {len(data)} bytes, over 56 KiB: nothing written")
    tmp = path + ".tmp"
    with open(tmp, "wb") as fh:
        fh.write(data)
    os.replace(tmp, path)
    mu = os.path.join(feed_dir, "pq-mu.bin")
    if os.path.exists(mu):
        os.remove(mu)
    print(f"co-signed: releases.json.next, {len(data)} bytes, verified with {which} {kid}")


def cmd_cosign_test(args):
    """cosign-test FEED_DIR [--test-key]: a dry run's or a rehearsal's
    co-signature, by the test key with OpenSSL (never KMS), made as KMS makes
    it (over mu) and attached by pq-attach.

    Without OpenSSL 3.5 or later a rehearsal refuses: rehearsal builds from
    0.1.0-rc.6 refuse a list without the co-signature, so the rehearsal
    would fail later and less clearly. A dry run goes on with a warning and
    a list without one: no app installs from a dry-run list (it is signed
    with the TEST key, which only rehearsal builds trust, and holds no
    rehearsal version, the only kind they install), and from 0.1.0-rc.6 no
    app takes it at all."""
    rest = list(args)
    flag(rest, "--test-key")
    feed_dir = rest[0]
    if openssl() is None:
        if REHEARSAL_MODE:
            die(REHEARSAL_NEEDS_OPENSSL + ": nothing co-signed")
        print("WARNING: no OpenSSL 3.5 or later: this dry-run list is NOT co-signed, so no app from "
              "0.1.0-rc.6 takes it (and no app installs from a dry run). A real signature and a rehearsal "
              "refuse to go on without OpenSSL, and a real publish refuses a list without a co-signature.",
              file=sys.stderr)
        return
    with open(os.path.join(feed_dir, "releases.json.next"), "rb") as fh:
        body = without_member(fh.read())
    with tempfile.TemporaryDirectory() as tmp:
        pem, pk = pq_test_key(tmp)
        sig = pq_sign_test(tmp, pem, pq_mu(pk, pq_message(body)), mu=True)
    cmd_pq_attach([feed_dir, base64.b64encode(sig).decode("ascii"), "--test-key"])


def cmd_openssl(_args):
    """openssl: the OpenSSL the co-signature uses, 3.5 or later, or refuse."""
    exe = need_openssl()
    print(subprocess.run([exe, "version"], capture_output=True, text=True, timeout=30).stdout.strip())


def cmd_key(_args):
    pub = bytes.fromhex(KEY_HEX)
    if not on_curve(pub):
        die("the pinned key is not on secp256k1")
    print(f"key id      {KEY_ID}")
    print(f"uncompressed {pub.hex()}")
    print(f"compressed  {compressed(pub).hex()}")
    print(f"address     {address_of(pub)}")


def self_test():
    assert keccak256(b"").hex() == "c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470"
    pub = bytes.fromhex(KEY_HEX)
    assert on_curve(pub), "the pinned key is on secp256k1"
    assert address_of(pub) == KEY_ADDRESS, address_of(pub)
    # The validator's test secret has this address (crates/releases and the
    # Desktop vector in src-tauri/src/updates/testdata).
    test_pub = public_of(TEST_SECRET)
    assert address_of(test_pub) == "0x601950F264f449538aF2c6342349F5DD3630F8b1", address_of(test_pub)
    d = digest(b"{}\n")
    r, s = der_to_rs(ecdsa_sign(TEST_SECRET, d))
    assert ecdsa_verify(test_pub, d, r, s)
    assert not ecdsa_verify(pub, d, r, s), "a TEST signature never verifies with the release key"
    assert not ecdsa_verify(test_pub, hashlib.sha256(b"6529 Validator releases v1\x00{}\n").digest(), r, s)
    assert der_to_rs(rs_to_der(r, N - s)) == (r, N - s)
    assert version_key("0.3.0-rc.1") < version_key("0.3.0") < version_key("0.10.0")
    assert is_rehearsal("0.0.900-rehearsal.1") and not is_rehearsal("0.1.0-rc.3")
    assert REHEARSAL_RE.match("0.0.900-rehearsal.2") and not REHEARSAL_RE.match("0.1.0-rehearsal.2")
    # The bundle: round trip, the website's pair id, strict parsing.
    data, sig = b'{"a":1}\n', b'{"s":2}\n'
    blob = bundle_bytes(data, sig)
    assert blob == b'{"version":1,"list":"eyJhIjoxfQo=","signature":"eyJzIjoyfQo="}', blob
    assert parse_bundle(blob) == (data, sig)
    assert pair_id(data, sig) == hashlib.sha256(b"8\n" + data + sig).hexdigest()[:32]
    assert pair_id(data, sig) != pair_id(data[:-1], data[-1:] + sig), "moving bytes between parts changes the pair"
    global QUIET
    QUIET = True
    for bad in (b'{"version":1,"list":"eyJhIjoxfQo","signature":"eyJzIjoyfQo="}',     # unpadded
                b'{"version":1,"list":"eyJhIjoxfQo=","signature":""}',               # empty
                b'{"version":2,"list":"eyJhIjoxfQo=","signature":"eyJzIjoyfQo="}',   # version
                b'{"version":true,"list":"eyJhIjoxfQo=","signature":"eyJzIjoyfQo="}',
                b'{"version":1,"list":"eyJhIjoxfQo=","signature":"eyJzIjoyfQo=","x":1}',
                b'{"version":1,"list":"eyJh IjoxfQo=","signature":"eyJzIjoyfQo="}',  # whitespace
                b'{"version":1,"list":"eyJhIjoxfQp=","signature":"eyJzIjoyfQo="}',   # non-canonical
                bundle_bytes(b"x" * (MAX_FEED_BYTES + 1), sig), bundle_bytes(data, b"s" * (MAX_SIG_BYTES + 1))):
        try:
            parse_bundle(bad)
        except SystemExit:
            continue
        raise AssertionError(f"accepted a bad bundle: {bad[:80]!r}")
    QUIET = False
    assert parse_bundle(bundle_bytes(b"x" * MAX_FEED_BYTES, b"s" * MAX_SIG_BYTES))[0] == b"x" * MAX_FEED_BYTES
    pq_self_test()
    print("self-test passed")


def pq_self_test():
    """The co-signature: the member put last and cut out again, the pinned
    key, and, with OpenSSL 3.5 or later, signing over mu with the test key
    (never KMS) and checking."""
    pk = pq_pinned_key()
    assert pq_key_id(pk) == PQ_KEY_ID and hashlib.sha256(pk).hexdigest() == PQ_KEY_SHA256
    body = b'{"format":1,"sequence":2,"published":"2026-12-06T20:00:00Z","releases":[]}\n'
    entry = pq_entry(PQ_KEY_ID, bytes(PQ_SIG_LEN))
    full = with_member(body, [entry])
    assert full.startswith(body[:-2] + PQ_FIELD) and full.endswith(b"]}\n")
    assert len(full) == len(body) + PQ_MEMBER_BYTES == len(body) + 6282
    assert pq_split(full) == (body, full[len(body) - 2 + len(PQ_FIELD) - 1:-2])
    assert pq_split(body) == (body, None) and without_member(full) == body
    assert pq_split(full[:-1]) == (body[:-1], pq_split(full)[1]), "without the final line break"
    for bad in (body.replace(b'{"format":1,', b'{"pq_signatures":[],"format":1,'),
                full.replace(b"]}\n", b'],"note":"x"}\n'),
                body[:-2] + b',"pq_signatures":{"algorithm":"ml-dsa-87"}}\n'):
        try:
            pq_split(bad)
        except ValueError:
            continue
        raise AssertionError(f"read a misplaced member: {bad[-60:]!r}")
    if openssl() is None:
        print("self-test: no OpenSSL 3.5 or later, so the co-signature's signing checks are skipped")
        return
    with tempfile.TemporaryDirectory() as tmp:
        pem, tpk = pq_test_key(tmp)
        msg = pq_message(body)
        sig = pq_sign_test(tmp, pem, pq_mu(tpk, msg), mu=True)
        assert len(sig) == PQ_SIG_LEN and pq_verify(tpk, msg, sig)
        assert sig == pq_sign_test(tmp, pem, msg), "signing over mu is signing the message"
        assert not pq_verify(pk, msg, sig), "a test co-signature never verifies with the pinned key"
        assert not pq_verify(tpk, b"6529 Validator releases v1\x00" + body, sig), "another domain"
        assert not pq_verify(tpk, pq_message(full), sig), "the list with the member in it"
        flipped = bytearray(sig)
        flipped[100] ^= 1
        assert not pq_verify(tpk, msg, bytes(flipped))


def main(argv):
    if not argv:
        sys.stdout.write(__doc__)
        return 2
    cmd, args = argv[0], list(argv[1:])
    global REHEARSAL_MODE
    if "--rehearsal" in args:
        args.remove("--rehearsal")
        REHEARSAL_MODE = True
    table = {"add": cmd_add, "set": cmd_set, "resign": cmd_resign, "withdraw": cmd_withdraw, "digest": cmd_digest,
             "sign-test": cmd_sign_test, "attach": cmd_attach, "verify": cmd_verify, "bundle": cmd_bundle,
             "check-bundle": cmd_check_bundle, "check-transition": cmd_check_transition,
             "served-check": cmd_served_check, "newest": cmd_newest,
             "sequence": cmd_sequence, "next-sha256": cmd_next_sha256, "next-newest": cmd_next_newest,
             "summary": cmd_summary, "release-files": cmd_release_files,
             "ledger-check": cmd_ledger_check, "ledger-add": cmd_ledger_add, "clock-check": cmd_clock_check,
             "spki-matches": cmd_spki_matches, "key": cmd_key, "pq-spki-matches": cmd_pq_spki_matches,
             "pq-mu": cmd_pq_mu, "pq-attach": cmd_pq_attach, "cosign-test": cmd_cosign_test, "openssl": cmd_openssl}
    if cmd == "self-test":
        self_test()
        return 0
    if cmd not in table:
        die(f"unknown command {cmd}")
    table[cmd](args)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
