"""Every sqlite3 connection a test opens is closed by the end of that test.

Python 3.13 warns (ResourceWarning) when an unclosed connection is collected, and `filterwarnings =
error` turns that into a failure of whichever test is running when the collector happens to run, so a leak
showed as a different failing test on every run. This check names the leaking test on any Python version.
`with sqlite3.connect(...)` commits or rolls back but does not close: use `contextlib.closing`.
"""

from __future__ import annotations

import gc
import sqlite3
import traceback
import weakref
from collections.abc import Iterator
from typing import Any

import pytest

_connect = sqlite3.connect


class _Tracked(sqlite3.Connection):
    closed_flag: list[bool]

    def close(self) -> None:
        super().close()
        self.closed_flag[0] = True


@pytest.fixture(autouse=True)
def every_connection_is_closed(monkeypatch: pytest.MonkeyPatch) -> Iterator[None]:
    opened: list[tuple[list[bool], str, weakref.ref[sqlite3.Connection]]] = []
    has_untracked_connection = False

    def connect(*args: Any, **kwargs: Any) -> sqlite3.Connection:
        nonlocal has_untracked_connection
        kwargs.setdefault("factory", _Tracked)
        connection: sqlite3.Connection = _connect(*args, **kwargs)
        flag = [False]
        if isinstance(connection, _Tracked):
            connection.closed_flag = flag
        else:
            flag[0] = True  # a caller's own factory: not tracked
            has_untracked_connection = True
        opened.append((flag, "".join(traceback.format_stack(limit=6)[:-1]), weakref.ref(connection)))
        return connection

    monkeypatch.setattr(sqlite3, "connect", connect)
    yield
    if has_untracked_connection or any(not flag[0] for flag, _, _ in opened):
        # Collect dropped connections here so their warnings land on the test that opened them.
        gc.collect()
    else:
        gc.collect(0)
    leaked = [where for flag, where, _ in opened if not flag[0]]
    for flag, _, ref in opened:
        connection = ref()
        if not flag[0] and connection is not None:
            connection.close()  # so the next test does not inherit it
    assert not leaked, f"{len(leaked)} sqlite3 connection(s) left open; first opened at:\n{leaked[0]}"
