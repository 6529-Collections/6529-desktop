"""Writes pq-cosign.json beside this file: the vectors for the check of the
release list's post-quantum co-signature (docs/updates.md, section 3, "The
post-quantum co-signature"; src-tauri/src/updates/pq.rs). Ported from the
validator's crates/releases/vectors/make_pq_vectors.py: the same cases, in
Desktop's domain.

Needs Python 3 and the `openssl` command, 3.5 or later (it has ML-DSA).
Every signature is made by a test key from a fixed seed, never 6529's, with
deterministic ML-DSA, so each run writes the same file:

    python3 -I src-tauri/src/updates/testdata/make_pq_vectors.py REAL_LIST

REAL_LIST is a real releases.json: the vectors keep its bytes and check the
co-signature over a list of real size. The file in this folder holds the
list 6529.io/desktop served on 2026-12-06 (sequence 1796063128).
"""

import base64
import hashlib
import json
import subprocess
import sys
import tempfile
from pathlib import Path

DOMAIN = b"6529 Desktop releases v1"
FIELD = b',"pq_signatures":['
# A test key: ML-DSA-87 from this key-generation seed. Never 6529's.
SEED = bytes([0x65] * 32)
SPKI_HEADER = bytes.fromhex("30820a32300b060960864801650304031303820a2100")
PK_LEN = 2592
SIG_LEN = 4627

RC = [
    0x0000000000000001, 0x0000000000008082, 0x800000000000808A, 0x8000000080008000,
    0x000000000000808B, 0x0000000080000001, 0x8000000080008081, 0x8000000000008009,
    0x000000000000008A, 0x0000000000000088, 0x0000000080008009, 0x000000008000000A,
    0x000000008000808B, 0x800000000000008B, 0x8000000000008089, 0x8000000000008003,
    0x8000000000008002, 0x8000000000000080, 0x000000000000800A, 0x800000008000000A,
    0x8000000080008081, 0x8000000000008080, 0x0000000080000001, 0x8000000080008008,
]
ROT = [[0, 36, 3, 41, 18], [1, 44, 10, 45, 2], [62, 6, 43, 15, 61], [28, 55, 25, 21, 56], [27, 20, 39, 8, 14]]
M64 = (1 << 64) - 1


def _rol(x, n):
    return ((x << n) | (x >> (64 - n))) & M64 if n else x


def _keccak_f(a):
    for rc in RC:
        c = [a[x][0] ^ a[x][1] ^ a[x][2] ^ a[x][3] ^ a[x][4] for x in range(5)]
        d = [c[(x - 1) % 5] ^ _rol(c[(x + 1) % 5], 1) for x in range(5)]
        a = [[a[x][y] ^ d[x] for y in range(5)] for x in range(5)]
        b = [[0] * 5 for _ in range(5)]
        for x in range(5):
            for y in range(5):
                b[y][(2 * x + 3 * y) % 5] = _rol(a[x][y], ROT[x][y])
        a = [[b[x][y] ^ (~b[(x + 1) % 5][y] & b[(x + 2) % 5][y]) for y in range(5)] for x in range(5)]
        a[0][0] ^= rc
    return a


def keccak256(data):
    """keccak-256 (Ethereum's), not SHA3-256."""
    rate = 136
    msg = bytearray(data) + b"\x01"
    while len(msg) % rate:
        msg.append(0)
    msg[-1] |= 0x80
    a = [[0] * 5 for _ in range(5)]
    for off in range(0, len(msg), rate):
        for i in range(rate // 8):
            a[i % 5][i // 5] ^= int.from_bytes(msg[off + 8 * i:off + 8 * i + 8], "little")
        a = _keccak_f(a)
    return b"".join(a[i % 5][i // 5].to_bytes(8, "little") for i in range(4))


def key_id(pk):
    return "0x" + keccak256(pk)[:20].hex()


def with_member(body, entries):
    """`body` (ending `}` and maybe a line break) with the member last."""
    end = body.rstrip(b"\n")
    assert end.endswith(b"}"), "a list ends with }"
    member = FIELD + b",".join(json.dumps(e, separators=(",", ":")).encode() for e in entries) + b"]"
    return end[:-1] + member + b"}" + body[len(end):]


class Signer:
    def __init__(self, tmp):
        self.tmp = Path(tmp)
        self.key = self.tmp / "test.pem"
        run(["openssl", "genpkey", "-algorithm", "ML-DSA-87", "-pkeyopt", "hexseed:" + SEED.hex(), "-out", str(self.key)])
        spki = self.tmp / "test.spki.der"
        run(["openssl", "pkey", "-in", str(self.key), "-pubout", "-outform", "DER", "-out", str(spki)])
        der = spki.read_bytes()
        assert der.startswith(SPKI_HEADER) and len(der) == len(SPKI_HEADER) + PK_LEN
        self.pk = der[len(SPKI_HEADER):]

    def sign(self, message, context=None):
        m = self.tmp / "m.bin"
        s = self.tmp / "s.bin"
        m.write_bytes(message)
        cmd = ["openssl", "pkeyutl", "-sign", "-inkey", str(self.key), "-rawin", "-in", str(m), "-out", str(s),
               "-pkeyopt", "deterministic:1"]
        if context is not None:
            cmd += ["-pkeyopt", "context-string:" + context]
        run(cmd)
        sig = s.read_bytes()
        assert len(sig) == SIG_LEN
        return sig

    def external_mu(self, message):
        """What KMS signs with MessageType EXTERNAL_MU: mu of FIPS 204
        (pure ML-DSA, empty context). The same signature as `sign`."""
        tr = hashlib.shake_256(self.pk).digest(64)
        mu = hashlib.shake_256(tr + b"\x00\x00" + message).digest(64)
        m = self.tmp / "mu.bin"
        s = self.tmp / "s.bin"
        m.write_bytes(mu)
        run(["openssl", "pkeyutl", "-sign", "-inkey", str(self.key), "-rawin", "-in", str(m), "-out", str(s),
             "-pkeyopt", "deterministic:1", "-pkeyopt", "mu:1"])
        return s.read_bytes()


def run(cmd):
    subprocess.run(cmd, check=True, capture_output=True)


def b64(sig):
    return base64.b64encode(sig).decode()


def main():
    if len(sys.argv) != 2:
        raise SystemExit(__doc__)
    real = Path(sys.argv[1]).read_bytes()
    with tempfile.TemporaryDirectory() as tmp:
        k = Signer(tmp)
        kid = key_id(k.pk)

        def entry(sig, key=kid, algorithm="ml-dsa-87"):
            return {"algorithm": algorithm, "key": key, "signature": b64(sig)}

        def cosigned(body, **kw):
            return with_member(body, [entry(k.sign(DOMAIN + b"\x00" + body), **kw)])

        base = b'{"format":1,"sequence":1796600000,"published":"2026-12-06T20:00:00Z","note":"a test list"}\n'
        good_sig = k.sign(DOMAIN + b"\x00" + base)
        assert k.external_mu(DOMAIN + b"\x00" + base) == good_sig, "external mu"
        flipped = bytearray(good_sig)
        flipped[100] ^= 0x01
        unsigned_tail = base.rstrip(b"\n")
        cases = []

        def case(name, list_bytes, expect):
            cases.append({"name": name, "expect": expect, "list": list_bytes.decode()})

        case("no co-signature", base, "absent")
        case("co-signed", with_member(base, [entry(good_sig)]), "verified")
        case("co-signed, no line break at the end", cosigned(unsigned_tail), "verified")
        case("the key id in capitals", with_member(base, [entry(good_sig, key="0x" + kid[2:].upper())]), "verified")
        case("the list changed after it was co-signed",
             with_member(base, [entry(good_sig)]).replace(b"1796600000", b"1796600001"), "failed")
        case("one bit of the signature changed", with_member(base, [entry(bytes(flipped))]), "failed")
        case("the signature one byte short", with_member(base, [entry(good_sig[:-1])]), "failed")
        case("the signature not base64",
             with_member(base, [{"algorithm": "ml-dsa-87", "key": kid, "signature": "not base64!"}]), "failed")
        case("signed without the domain", with_member(base, [entry(k.sign(b"\x00" + base))]), "failed")
        case("signed with a context string",
             with_member(base, [entry(k.sign(DOMAIN + b"\x00" + base, context="6529 Desktop releases v1"))]),
             "failed")
        case("signed in the validator's domain",
             with_member(base, [entry(k.sign(b"6529 Validator releases v1\x00" + base))]), "failed")
        case("signed over the list with the member in it",
             with_member(base, [entry(k.sign(DOMAIN + b"\x00" + with_member(base, [entry(good_sig)])))]), "failed")
        case("a key this release does not know", with_member(base, [entry(good_sig, key="0x" + "5e" * 20)]),
             "unknown")
        case("an algorithm this release does not know",
             with_member(base, [entry(good_sig, algorithm="slh-dsa-shake-128s")]), "unknown")
        case("an unknown algorithm, then a good signature",
             with_member(base, [entry(good_sig, algorithm="slh-dsa-shake-128s"), entry(good_sig)]), "verified")
        case("a good signature and a bad one by the same key",
             with_member(base, [entry(good_sig), entry(bytes(flipped))]), "failed")
        case("an empty list of signatures", with_member(base, []), "malformed")
        case("the member is not last",
             base.replace(b'{"format":1,', b'{"format":1,"pq_signatures":[' + json.dumps(entry(good_sig),
                          separators=(",", ":")).encode() + b"],", 1), "malformed")
        case("something after the member",
             with_member(base, [entry(good_sig)]).replace(b"]}\n", b'],"note2":"x"}\n'), "malformed")
        case("an entry without its signature",
             with_member(base, [{"algorithm": "ml-dsa-87", "key": kid}]), "malformed")
        case("the member is not an array",
             base.rstrip(b"\n")[:-1] + b',"pq_signatures":{"algorithm":"ml-dsa-87"}}\n', "malformed")
        case("a real list, co-signed", cosigned(real), "verified")
        case("a real list, changed after it was co-signed",
             cosigned(real).replace(b'"sequence":', b'"sequence":1', 1), "failed")
        out = {
            "about": "The release list's post-quantum co-signature (docs/updates.md, section 3, \"The "
                     "post-quantum co-signature\"). Each case is a whole releases.json and what "
                     "updates::pq::check makes of it with the test key below. Written by make_pq_vectors.py.",
            "domain": DOMAIN.decode(),
            "algorithm": "ml-dsa-87",
            "test_key_seed": SEED.hex(),
            "test_key_note": "An ML-DSA-87 test key made from this key-generation seed. Never 6529's.",
            "public_key": k.pk.hex(),
            "key_id": kid,
            "real_list_note": "The list 6529.io/desktop served on 2026-12-06, sequence 1796063128, its bytes "
                              "unchanged.",
            "real_list_sha256": hashlib.sha256(real).hexdigest(),
            "cases": cases,
        }
    path = Path(__file__).with_name("pq-cosign.json")
    path.write_text(json.dumps(out, indent=1, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"{path}: {len(cases)} cases, key {kid}")


if __name__ == "__main__":
    assert keccak256(b"").hex() == "c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470"
    main()
