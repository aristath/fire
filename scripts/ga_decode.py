#!/usr/bin/env python3
"""Decode a Google Authenticator "Export accounts" QR (otpauth-migration)
back into TOTP secrets (base32), so an authenticator like ibg-controller can
generate codes independently.

Usage:
  ga_decode.py                 -> run self-test (decoder round-trip proof)
  ga_decode.py <qr_image.png>  -> decode a screenshot of the export QR
  ga_decode.py <otpauth-migration://...>  -> decode a raw URI

Schema: Google Authenticator MigrationPayload (proto2).
  MigrationPayload.otp_parameters = field 1 (repeated OtpParameters)
  OtpParameters.secret = field 1 (bytes), .name = 2, .issuer = 3,
  .algorithm = 4, .digits = 5, .type = 6, .counter = 7, .period = 8
"""

from __future__ import annotations

import base64
import sys
import urllib.parse
from collections.abc import Iterator

# ------------------------- minimal protobuf wire parser -------------------------


def _read_varint(buf: bytes, i: int) -> tuple[int, int]:
    result = 0
    shift = 0
    while True:
        b = buf[i]
        i += 1
        result |= (b & 0x7F) << shift
        if not (b & 0x80):
            return result, i
        shift += 7


def _fields(buf: bytes) -> Iterator[tuple[int, int, int | bytes]]:
    """Yield (field_number, wire_type, value). value = int (varint) or bytes."""
    i = 0
    n = len(buf)
    while i < n:
        tag, i = _read_varint(buf, i)
        fn, wt = tag >> 3, tag & 7
        v: int | bytes
        if wt == 0:
            v, i = _read_varint(buf, i)
        elif wt == 2:
            ln, i = _read_varint(buf, i)
            v = buf[i : i + ln]
            i += ln
        elif wt == 5:
            v, i = buf[i : i + 4], i + 4
        elif wt == 1:
            v, i = buf[i : i + 8], i + 8
        else:
            raise ValueError(f"unsupported wire type {wt}")
        yield fn, wt, v


_ALG = {0: "unspecified", 1: "SHA1", 2: "SHA256", 3: "SHA512", 4: "MD5"}
_DIGITS = {0: 0, 1: 6, 2: 8}  # DigitCount enum -> actual digit count
_TOK = {0: "unspecified", 1: "HOTP", 2: "TOTP"}


def parse_migration_payload(raw: bytes) -> list[dict[str, object]]:
    entries: list[dict[str, object]] = []
    for fn, wt, val in _fields(raw):
        if fn == 1 and wt == 2 and isinstance(val, bytes):  # otp_parameters
            e: dict[str, object] = {}
            for ofn, owt, oval in _fields(val):
                if ofn == 1 and owt == 2:
                    e["secret"] = oval
                elif ofn == 2 and owt == 2 and isinstance(oval, bytes):
                    e["name"] = oval.decode("utf-8", "replace")
                elif ofn == 3 and owt == 2 and isinstance(oval, bytes):
                    e["issuer"] = oval.decode("utf-8", "replace")
                elif ofn == 4 and owt == 0 and isinstance(oval, int):
                    e["algorithm"] = _ALG.get(oval, str(oval))
                elif ofn == 5 and owt == 0 and isinstance(oval, int):
                    e["digits"] = _DIGITS.get(oval, oval)
                elif ofn == 6 and owt == 0 and isinstance(oval, int):
                    e["type"] = _TOK.get(oval, str(oval))
                elif ofn == 7 and owt == 0:
                    e["counter"] = oval
                elif ofn == 8 and owt == 2 and isinstance(oval, bytes):
                    e["field8"] = oval.decode("utf-8", "replace")
            entries.append(e)
    return entries


def b32(secret_bytes: bytes) -> str:
    return base64.b32encode(secret_bytes).decode().rstrip("=")


def _b64decode_flex(s: str) -> bytes:
    """Handle standard and url-safe base64, with or without padding."""
    s = s.replace("-", "+").replace("_", "/")
    s += "=" * ((4 - len(s) % 4) % 4)
    return base64.b64decode(s)


def decode_migration_uri(uri: str) -> list[dict[str, object]]:
    idx = uri.find("data=")
    if idx < 0:
        raise ValueError("no data= parameter in URI")
    raw = uri[idx + 5 :].split("&")[0]
    decoded = urllib.parse.unquote(raw)  # %XX -> bytes; keeps '+' literal
    payload = _b64decode_flex(decoded)
    entries = parse_migration_payload(payload)
    for e in entries:
        sec = e.get("secret")
        if isinstance(sec, bytes):
            e["secret_base32"] = b32(sec)
    return entries


def decode_qr_image(path: str) -> str:
    # OpenCV is an optional runtime dependency (absent from static-analysis
    # environments); import it lazily so the module loads cleanly without it.
    try:
        import cv2  # type: ignore
    except ImportError as exc:
        raise SystemExit(
            "decoding a QR *image* needs OpenCV — install it with:\n"
            "    pip install opencv-python-headless"
        ) from exc
    img = cv2.imread(path)
    if img is None:
        raise ValueError(f"could not read image: {path}")
    data, _pts, _straight = cv2.QRCodeDetector().detectAndDecode(img)
    if not data:
        raise ValueError("no QR code detected in image")
    return data


# ------------------------------- self-test ------------------------------------


def _enc_varint(n: int) -> bytes:
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            break
    return bytes(out)


def _fld(fn: int, wt: int, val: int | str | bytes) -> bytes:
    tag = _enc_varint((fn << 3) | wt)
    if wt == 2:
        raw = val if isinstance(val, bytes) else str(val).encode()
        return tag + _enc_varint(len(raw)) + raw
    if isinstance(val, int):
        return tag + _enc_varint(val)
    raise TypeError(f"varint field expects an int, got {type(val).__name__}")


def selftest() -> None:
    """Prove the core decoder: build a known MigrationPayload, round-trip it
    through the URI parser, and assert every field comes back correct."""
    secret = bytes([0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x23, 0x45, 0x67, 0x89, 0xAB])
    otp = (
        _fld(1, 2, secret)
        + _fld(2, 2, "IBKR")
        + _fld(3, 2, "interactivebrokers.com")
        + _fld(4, 0, 1)
        + _fld(5, 0, 1)
        + _fld(6, 0, 2)
    )
    payload = _fld(1, 2, otp)
    uri = "otpauth-migration://offline?data=" + base64.b64encode(payload).decode()

    e = decode_migration_uri(uri)[0]
    assert e["secret"] == secret, "secret bytes mismatch"
    assert e["secret_base32"] == b32(secret)
    assert e["issuer"] == "interactivebrokers.com"
    assert e["algorithm"] == "SHA1"
    assert e["digits"] == 6
    assert e["type"] == "TOTP"
    print("SELF-TEST PASSED  (URI -> protobuf -> base32 round-trip OK)")
    print("  issuer    :", e["issuer"])
    print("  name      :", e["name"])
    print(
        "  algorithm :", e["algorithm"], "| digits:", e["digits"], "| type:", e["type"]
    )
    print("  secret b32:", e["secret_base32"])


if __name__ == "__main__":
    if len(sys.argv) > 1:
        arg = sys.argv[1]
        if arg.startswith("otpauth-migration://"):
            results = decode_migration_uri(arg)
        else:
            decoded = decode_qr_image(arg)
            print("decoded URI:", decoded[:90], "...")
            results = decode_migration_uri(decoded)
        for e in results:
            print(
                f"  {e.get('issuer', '?')!s:24} {e.get('name', '?')!s:20} "
                f"{e.get('type', 'TOTP')!s:5} {e.get('algorithm', 'SHA1')!s:7} "
                f"d={e.get('digits', 6)} p={e.get('period', 30)}  "
                f"secret={e.get('secret_base32')}"
            )
    else:
        selftest()
