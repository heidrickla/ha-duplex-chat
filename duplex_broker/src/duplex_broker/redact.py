"""Redaction of text the broker keeps from an adapter: the shapes a credential usually has, and any run of 32
or more hex digits. The same patterns as the adapter's `crates/duplex/src/redact.rs`, so text redacted
there passes unchanged and text that was not is caught here."""

from __future__ import annotations

import re

_SHAPES = tuple(
    (label, re.compile(pattern))
    for label, pattern in (
        ("vault token", r"\b(?:hvs|hvb|hvr)\.[A-Za-z0-9_\-]{20,}\b|\bs\.[A-Za-z0-9]{24}\b"),
        ("private key block", r"-----BEGIN [A-Z ]*PRIVATE KEY-----"),
        ("aws access key", r"\bAKIA[0-9A-Z]{16}\b"),
        ("github token", r"\bgh[pousr]_[A-Za-z0-9]{30,}\b"),
        ("bearer token", r"(?i)\bbearer\s+[A-Za-z0-9\-_.]{30,}"),
        # NAME = value where the name says secret and the value is long and not a placeholder.
        (
            "credential assignment",
            r"(?i)\b[A-Z0-9_]*(?:PASSWORD|PASSWD|SECRET|TOKEN|API[_-]?KEY)\b\s*[:=]\s*"
            r"""["']?[A-Za-z0-9+/=_\-]{16,}""",
        ),
    )
)
_BLOB = re.compile(r"[A-Za-z0-9+/]{48,}={0,2}")
_HEX_RUN = re.compile(r"[0-9a-fA-F]{32,}")
_HEX = frozenset("0123456789abcdefABCDEF")
_DIGEST_LABEL = "sha256:"


def _blob(found: re.Match[str]) -> str:
    # 48 or more base64-like characters that are not all hex (a git sha is 40 hex digits).
    run = found.group(0)
    return run if all(c in _HEX for c in run[:48]) else "[redacted:long opaque blob]"


def _hex_run(found: re.Match[str]) -> str:
    # A SHA-256 digest passes only behind its label and in its exact shape.
    run = found.group(0)
    labelled = found.string[: found.start()].endswith(_DIGEST_LABEL)
    if labelled and len(run) == 64 and run == run.lower():
        return run
    return "[redacted:hex run]"


def redact(text: str) -> str:
    """Replace anything shaped like a credential with `[redacted:<label>]`."""
    for label, pattern in _SHAPES:
        text = pattern.sub(f"[redacted:{label}]", text)
    return _HEX_RUN.sub(_hex_run, _BLOB.sub(_blob, text))
