import logging

import pytest

from duplex_broker.__main__ import FailuresOnly, log_level


@pytest.mark.parametrize(
    ("value", "expected"),
    [("", "info"), ("  ", "info"), ("bogus", "info"), ("DEBUG", "debug"), ("warning", "warning")],
)
def test_an_empty_or_unknown_log_level_option_means_info(
    monkeypatch: pytest.MonkeyPatch, value: str, expected: str
) -> None:
    monkeypatch.setenv("DUPLEX_LOG_LEVEL", value)
    assert log_level() == expected


def test_no_log_level_option_means_info(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("DUPLEX_LOG_LEVEL", raising=False)
    assert log_level() == "info"


def access_record(status: object) -> logging.LogRecord:
    return logging.LogRecord(
        "uvicorn.access",
        logging.INFO,
        __file__,
        1,
        '%s - "%s %s HTTP/%s" %d',
        ("127.0.0.1:5", "POST", "/api/adapter/turn", "1.1", status),
        None,
    )


@pytest.mark.parametrize(
    ("status", "kept"), [(200, False), (204, False), (399, False), (400, True), (503, True)]
)
def test_the_access_log_keeps_only_failed_requests(status: int, kept: bool) -> None:
    assert FailuresOnly().filter(access_record(status)) is kept


def test_an_access_record_of_another_shape_is_kept() -> None:
    record = logging.LogRecord("uvicorn.access", logging.INFO, __file__, 1, "plain", None, None)
    assert FailuresOnly().filter(record) is True
