#!/usr/bin/env python3
"""Independent reference implementation of xin's hashing rules, used to cross-check
the golden vectors produced by the Rust implementation.

Implements, from docs/design.md alone:
  D-7  object (Merkle) hashing
  D-24 canonical record encoding (RFC 8785 subset) and the b64 bytes convention
  D-25 typed hash ids

Usage: xin_ref.py <vectors dir>   (needs the `blake3` Python package)
Exit status 0 means every vector in expected.json matches.
"""

import base64
import json
import sys
from pathlib import Path

from blake3 import blake3

MAX_SAFE_INT = 2**53 - 1


def H(data: bytes) -> bytes:
    return blake3(data).digest()


def typed(prefix: str, digest: bytes) -> str:
    return f"{prefix}_{digest.hex()}"


# ---- D-7 ---------------------------------------------------------------------------

def file_hash(exec_: bool, content: bytes) -> bytes:
    return H(b"xin-file\0" + bytes([1 if exec_ else 0])
             + len(content).to_bytes(8, "little") + H(content))


def link_hash(target: bytes) -> bytes:
    return H(b"xin-link\0" + target)


def dir_hash(entries: dict) -> bytes:
    pre = b"xin-dir\0"
    for name in sorted(entries):  # bytes sort bytewise
        assert name not in (b"", b".", b"..") and b"/" not in name and b"\0" not in name
        pre += name + b"\0" + entries[name]
    return H(pre)


def tree_hash(desc) -> tuple[bytes, bytes | None]:
    """Returns (node hash, blob hash if a file)."""
    if "file" in desc:
        f = desc["file"]
        if "hex" in f:
            content = bytes.fromhex(f["hex"])
        else:
            content = bytes(i % 251 for i in range(f["pattern"]))
        return file_hash(f["exec"], content), H(content)
    if "link" in desc:
        return link_hash(bytes.fromhex(desc["link"])), None
    entries = {}
    for name_hex, child in desc["dir"]:
        name = bytes.fromhex(name_hex)
        assert name not in entries, "duplicate name"
        entries[name] = tree_hash(child)[0]
    return dir_hash(entries), None


# ---- D-24 --------------------------------------------------------------------------

class Reject(Exception):
    pass


def _no_float(s):
    raise Reject("Float")


def _pairs(pairs):
    keys = [k for k, _ in pairs]
    if len(set(keys)) != len(keys):
        raise Reject("NotCanonical")  # duplicate keys can never be canonical
    return dict(pairs)


def parse(text: bytes):
    try:
        v = json.loads(text.decode("utf-8"), parse_float=_no_float,
                       parse_constant=_no_float, object_pairs_hook=_pairs)
    except Reject:
        raise
    except Exception as e:
        raise Reject("Json") from e
    _check_ints(v)
    return v


def _check_ints(v):
    if isinstance(v, bool) or v is None or isinstance(v, str):
        return
    if isinstance(v, int):
        if abs(v) > MAX_SAFE_INT:
            raise Reject("IntRange")
    elif isinstance(v, list):
        for x in v:
            _check_ints(x)
    elif isinstance(v, dict):
        for x in v.values():
            _check_ints(x)


_SHORT = {'"': '\\"', "\\": "\\\\", "\b": "\\b", "\t": "\\t",
          "\n": "\\n", "\f": "\\f", "\r": "\\r"}


def enc_str(s: str) -> str:
    out = ['"']
    for c in s:
        if c in _SHORT:
            out.append(_SHORT[c])
        elif ord(c) < 0x20:
            out.append(f"\\u{ord(c):04x}")
        else:
            out.append(c)
    out.append('"')
    return "".join(out)


def encode(v) -> bytes:
    def go(v) -> str:
        if v is None:
            return "null"
        if v is True:
            return "true"
        if v is False:
            return "false"
        if isinstance(v, int):
            return str(v)
        if isinstance(v, str):
            return enc_str(v)
        if isinstance(v, list):
            return "[" + ",".join(go(x) for x in v) + "]"
        if isinstance(v, dict):
            # RFC 8785: sort by UTF-16 code units == bytewise UTF-16BE comparison.
            keys = sorted(v, key=lambda k: k.encode("utf-16-be", "surrogatepass"))
            return "{" + ",".join(enc_str(k) + ":" + go(v[k]) for k in keys) + "}"
        raise TypeError(type(v))
    try:
        return go(v).encode("utf-8")
    except UnicodeEncodeError as e:  # lone surrogates
        raise Reject("Json") from e


def decode_canonical(text: bytes):
    v = parse(text)
    if encode(v) != text:
        raise Reject("NotCanonical")
    return v


def bytes_value(data: bytes):
    try:
        return data.decode("utf-8")
    except UnicodeDecodeError:
        return {"b64": base64.b64encode(data).decode("ascii")}


def bytes_from_value(v) -> bytes:
    if isinstance(v, str):
        return v.encode("utf-8")
    if isinstance(v, dict) and len(v) == 1 and isinstance(v.get("b64"), str):
        enc = v["b64"]
        try:
            data = base64.b64decode(enc, validate=True)
        except Exception as e:
            raise Reject("BadBase64") from e
        if base64.b64encode(data).decode("ascii") != enc:
            raise Reject("BadBase64")
        try:
            data.decode("utf-8")
        except UnicodeDecodeError:
            return data
        raise Reject("NonCanonicalB64")
    raise Reject("NotBytes")


# ---- driver ------------------------------------------------------------------------

def main(vdir: Path) -> int:
    inputs = json.loads((vdir / "inputs.json").read_text())
    expected = json.loads((vdir / "expected.json").read_text())
    failures = 0

    def check(section, name, got, want):
        nonlocal failures
        if got != want:
            failures += 1
            print(f"MISMATCH {section}: {name}\n  ref: {got}\n  exp: {want}")

    for inp, exp in zip(inputs["tree"], expected["tree"], strict=True):
        node, blob = tree_hash(inp["tree"])
        check("tree", inp["name"], typed("oh", node), exp["oh"])
        if blob is not None or "blob" in exp:
            check("tree/blob", inp["name"], typed("blob", blob), exp.get("blob"))

    for inp, exp in zip(inputs["canon"], expected["canon"], strict=True):
        b = encode(parse(inp["input"].encode("utf-8")))
        check("canon", inp["name"], b.decode("utf-8"), exp["canonical"])
        check("canon/ih", inp["name"], typed("ih", H(b)), exp["ih"])
        decode_canonical(b)

    for inp, exp in zip(inputs["bytes"], expected["bytes"], strict=True):
        raw = bytes.fromhex(inp["hex"])
        v = bytes_value(raw)
        check("bytes", inp["name"], encode(v).decode("utf-8"), exp["encoded"])
        check("bytes/roundtrip", inp["name"], bytes_from_value(v), raw)

    for inp in inputs["reject"]:
        try:
            decode_canonical(inp["input"].encode("utf-8"))
            got = "accepted"
        except Reject as e:
            got = str(e)
        if got not in inp["error"].split("|"):
            check("reject", inp["name"], got, inp["error"])

    for inp in inputs["bytes_reject"]:
        try:
            bytes_from_value(parse(inp["value"].encode("utf-8")))
            got = "accepted"
        except Reject as e:
            got = str(e)
        check("bytes_reject", inp["name"], got, inp["error"])

    n = sum(len(inputs[k]) for k in ("tree", "canon", "bytes", "reject", "bytes_reject"))
    print(f"{n} vectors checked, {failures} mismatches")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main(Path(sys.argv[1])))
