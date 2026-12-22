"""Connecting a computer: the one-time code, the scripts the pasted command fetches, the computer's own
token and what ending it stops."""

from __future__ import annotations

import logging
import re
import shutil
import subprocess
import time
import uuid
from collections.abc import Iterator
from pathlib import Path
from typing import Any

import pytest
from fastapi.testclient import TestClient
from starlette.websockets import WebSocketDisconnect

from duplex_broker import __version__, connect
from duplex_broker.api import Settings, create_app
from duplex_broker.store import Forbidden, Store

CODE = "pair-me"
ENROLL = "enroll-me"
Headers = dict[str, str]


@pytest.fixture
def store() -> Iterator[Store]:
    s = Store(":memory:")
    yield s
    s.close()


@pytest.fixture
def client(store: Store) -> Iterator[TestClient]:
    with TestClient(create_app(store, Settings(pairing_code=CODE, enrollment_token=ENROLL))) as c:
        yield c


@pytest.fixture
def owner(client: TestClient) -> Headers:
    return {"x-csrf-token": client.post("/api/pair", json={"code": CODE}).json()["csrf"]}


def new_code(client: TestClient, owner: Headers, address: str = "192.0.2.10") -> str:
    page = client.post("/api/computers/command", json={"address": address}, headers=owner)
    assert page.status_code == 200, page.text
    found = re.search(r"code=([\w-]+)", page.json()["connect"]["shell"])
    assert found
    return found[1]


def claim(client: TestClient, code: str, name: str = "desk") -> Any:
    return client.post("/connect/claim", json={"code": code, "name": name})


def connected(client: TestClient, owner: Headers, name: str = "desk") -> str:
    answer = claim(client, new_code(client, owner), name)
    assert answer.status_code == 201, answer.text
    return str(answer.json()["token"])


def bearer(token: str) -> Headers:
    return {"authorization": f"Bearer {token}"}


def register(client: TestClient, token: str, native: str, held: str | None = None) -> Any:
    body = {
        "provider": "claude",
        "native_id": native,
        "title": "Work " + native[:6],
        "workspace": "w",
        "endpoint_ref": "e",
        "capabilities": {"receive_messages": "verified"},
        **({"current_token": held} if held else {}),
    }
    return client.post("/api/adapter/register", headers=bearer(token), json=body)


def test_a_code_works_once_and_gives_a_computer_its_own_token(
    client: TestClient, owner: Headers, store: Store, caplog: pytest.LogCaptureFixture
) -> None:
    caplog.set_level(logging.DEBUG)
    code = new_code(client, owner)
    first = claim(client, code, "Desk PC.lan")
    token = first.json()["token"]
    assert first.json()["name"] == "Desk-PC"
    assert claim(client, code).status_code == 403
    assert claim(client, new_code(client, owner), "Desk PC").json()["name"] == "Desk-PC-2"
    page = client.get("/api/computers").json()
    assert [c["name"] for c in page["computers"]] == ["Desk-PC", "Desk-PC-2"] and page["connect"] is None
    assert token not in client.get("/api/computers").text and token not in caplog.text
    with store._read() as db:
        assert token not in str([tuple(r) for r in db.execute("SELECT * FROM computers")])
    assert client.get("/connect/computer", headers=bearer(token)).json() == {
        "name": "Desk-PC",
        "version": __version__,
    }


def test_a_new_code_replaces_the_last_and_an_old_one_ends(
    client: TestClient, owner: Headers, monkeypatch: pytest.MonkeyPatch
) -> None:
    replaced, code = new_code(client, owner), new_code(client, owner)
    assert claim(client, replaced).status_code == 403
    now = time.time()
    monkeypatch.setattr(time, "time", lambda: now + connect.CODE_MINUTES * 60 + 1)
    assert claim(client, code).status_code == 403
    assert client.get("/api/computers").json()["connect"] is None


def test_wrong_codes_hold_up_only_the_address_they_come_from() -> None:
    codes = connect.Codes()
    codes.new("ha:8790")
    current = codes.current()
    assert current
    for _ in range(connect.WRONG_LIMIT):
        with pytest.raises(Forbidden, match="already used"):
            codes.take("x" * 24, "192.0.2.66")
    with pytest.raises(Forbidden, match="Too many"):
        codes.take(current[0], "192.0.2.66")
    codes.take(current[0], "192.0.2.7")


def test_only_the_owner_makes_codes_and_ends_computers(client: TestClient, owner: Headers) -> None:
    token = connected(client, owner)
    client.cookies.clear()
    computer = "/api/computers/" + uuid.uuid4().hex
    for headers in ({}, bearer(ENROLL), bearer(token)):
        assert client.get("/api/computers", headers=headers).status_code in (401, 403)
        assert client.delete(computer, headers=headers).status_code in (401, 403)
        answer = client.post("/api/computers/command", json={"address": "h"}, headers=headers)
        assert answer.status_code in (401, 403)


def test_ending_one_computer_stops_it_and_its_sessions_and_nothing_else(
    client: TestClient, owner: Headers, store: Store
) -> None:
    mine, other = connected(client, owner, "one"), connected(client, owner, "two")
    natives = [uuid.uuid4().hex for _ in range(3)]
    tokens = []
    for token, native in zip((mine, other, ENROLL), natives, strict=True):
        answer = register(client, token, native)
        assert answer.status_code == 201, answer.text
        tokens.append(answer.json()["token"])
    listed = {c["name"]: c for c in client.get("/api/computers").json()["computers"]}
    assert (listed["one"]["sessions"], listed["two"]["sessions"]) == (1, 1)
    assert listed["one"]["last_seen_at"] >= listed["one"]["connected_at"]
    ended = client.delete(f"/api/computers/{listed['one']['id']}", headers=owner)
    assert ended.status_code == 204
    assert register(client, mine, uuid.uuid4().hex).status_code == 401
    assert client.get("/connect/computer", headers=bearer(mine)).status_code == 403
    alive = [client.get("/api/adapter/notices", headers=bearer(t)).status_code for t in tokens]
    assert alive == [403, 200, 200]
    # The computer connects again: its session takes its place back with the token that ended.
    again = connected(client, owner, "one")
    back = register(client, again, natives[0], tokens[0])
    assert back.status_code == 201, back.text
    assert client.delete("/api/computers/" + uuid.uuid4().hex, headers=owner).status_code == 404


def test_ending_a_computer_closes_the_open_stream_of_its_session(client: TestClient, owner: Headers) -> None:
    mine = register(client, connected(client, owner), uuid.uuid4().hex).json()["token"]
    other = register(client, ENROLL, uuid.uuid4().hex).json()["token"]
    with (
        client.websocket_connect("/api/adapter/stream", headers=bearer(mine)) as ended,
        client.websocket_connect("/api/adapter/stream", headers=bearer(other)) as kept,
    ):
        for stream in (ended, kept):
            assert [stream.receive_json()["type"] for _ in range(2)] == ["ready", "nudge"]
        computer = client.get("/api/computers").json()["computers"][0]["id"]
        assert client.delete(f"/api/computers/{computer}", headers=owner).status_code == 204
        assert ended.receive_json()["type"] == "error"
        with pytest.raises(WebSocketDisconnect) as closed:
            ended.receive_json()
        assert closed.value.code == 4401
        assert client.get("/api/adapter/notices", headers=bearer(other)).status_code == 200


def test_a_session_registering_while_its_computer_ends_gets_no_token(store: Store) -> None:
    _, token = store.add_computer("desk")
    computer = store.computer_of(token)
    assert computer
    store.remove_computer(computer)
    with pytest.raises(Forbidden, match="access has ended"):
        store.register_binding("claude", uuid.uuid4().hex, "T", "w", "e", {}, computer_id=computer)
    assert store.list_bindings() == []


def test_a_session_belongs_to_the_computer_that_registered_it_last(
    client: TestClient, owner: Headers
) -> None:
    native, token = uuid.uuid4().hex, connected(client, owner)
    held = register(client, ENROLL, native).json()["token"]
    held = register(client, token, native, held).json()["token"]
    assert client.get("/api/computers").json()["computers"][0]["sessions"] == 1
    assert register(client, ENROLL, native, held).status_code == 201
    assert client.get("/api/computers").json()["computers"][0]["sessions"] == 0


def test_a_computer_ends_its_own_access(client: TestClient, owner: Headers) -> None:
    token = connected(client, owner)
    assert client.post("/connect/release", headers=bearer(ENROLL)).status_code == 403
    assert client.post("/connect/release", headers=bearer(token)).json() == {"disconnected": "desk"}
    assert client.post("/connect/release", headers=bearer(token)).status_code == 403
    assert client.get("/api/computers").json()["computers"] == []


def test_sessions_enroll_without_the_option_only_from_a_connected_computer(store: Store) -> None:
    with TestClient(create_app(store, Settings(pairing_code=CODE))) as client:
        owner = {"x-csrf-token": client.post("/api/pair", json={"code": CODE}).json()["csrf"]}
        for token in ("", "None", "dcc_" + "x" * 43):
            assert register(client, token, uuid.uuid4().hex).status_code == 401
        assert register(client, connected(client, owner), uuid.uuid4().hex).status_code == 201


def test_the_scripts_hold_the_code_and_nothing_a_header_could_add(client: TestClient, owner: Headers) -> None:
    code = new_code(client, owner)
    for name in ("connect", "connect.ps1", "disconnect", "disconnect.ps1"):
        text = client.get(f"/{name}", params={"code": code}).text
        assert "@" not in re.sub(r"\$@|user@", "", text), text
        assert f"/v{__version__}" in text
        assert (code in text) == name.startswith("connect")
    assert client.get("/connect", params={"code": "x'; rm -rf ~; '"}).status_code == 400
    assert client.get("/connect").status_code == 400
    bad = client.get("/connect", params={"code": code}, headers={"host": "a';id;'"})
    assert bad.status_code == 400 and "id" not in bad.text
    assert client.get("/connect", params={"code": code}).headers["cache-control"] == "no-store"
    assert claim(client, code).status_code == 201, "fetching the script does not use the code up"


@pytest.mark.skipif(not shutil.which("sh"), reason="needs a shell")
def test_the_shell_script_says_when_there_is_nothing_to_download(tmp_path: Path) -> None:
    script = connect.script(False, "connect", "http://127.0.0.1:9", "c" * 24, "http://127.0.0.1:9/none")
    done = subprocess.run(
        ["sh"],
        input=script,
        env={"HOME": str(tmp_path), "PATH": "/usr/bin:/bin"},
        capture_output=True,
        text=True,
    )
    assert done.returncode == 1 and "nothing was changed" in done.stderr
    assert list(tmp_path.iterdir()) == []


@pytest.mark.parametrize(
    ("typed", "address"),
    [
        ("192.0.2.10", "192.0.2.10:8790"),
        (" http://ha.lan:8123/lovelace ", "ha.lan:8790"),
        ("https://ha.lan/", "ha.lan:8790"),
        ("ha.lan:8123", "ha.lan:8790"),
        ("ha.lan:9000", "ha.lan:9000"),
        ("[2001:db8::1]", "[2001:db8::1]:8790"),
    ],
)
def test_an_address_is_taken_as_people_type_it(typed: str, address: str) -> None:
    assert connect.clean_address(typed, 8790) == address


@pytest.mark.parametrize("typed", ["", "a b", "a';id;'", "$(id)", 'x"y', "ha.lan/`id`"])
def test_an_address_that_a_shell_would_read_is_refused(
    client: TestClient, owner: Headers, typed: str
) -> None:
    answer = client.post("/api/computers/command", json={"address": typed}, headers=owner)
    assert answer.status_code in (400, 422), answer.text


def test_the_address_suggested_is_one_that_reaches_the_broker(store: Store) -> None:
    config = {"external_url": "https://home.example.com", "internal_url": "http://192.0.2.5:8123"}
    port: dict[str, int | None] = {"8790/tcp": 18790}

    def get(path: str) -> Any:
        return config if path == "/core/api/config" else {"data": {"network": port}}

    app = create_app(store, Settings(pairing_code=CODE, supervisor=get))
    with TestClient(app) as client:
        client.post("/api/pair", json={"code": CODE})

        def page(host: str) -> Any:
            return client.get("/api/computers", headers={"x-forwarded-host": host}).json()

        assert page("ha.lan:8123")["address"] == "ha.lan:18790"
        assert page("home.example.com")["address"] == "192.0.2.5:18790"
        assert page("abc.ui.nabu.casa")["address"] == "192.0.2.5:18790"
        assert page("a';id")["address"] == "192.0.2.5:18790"
        port["8790/tcp"] = None
        assert page("ha.lan")["port_off"] is True

        def broken(path: str) -> Any:
            raise OSError("no supervisor")

    assert connect.Network(broken).port() == 8790
    assert connect.Network(broken).host("") == "homeassistant.local"


def test_a_store_from_before_keeps_its_sessions(tmp_path: Path) -> None:
    from contextlib import closing
    from sqlite3 import connect as open_db

    path = tmp_path / "duplex.db"
    with (
        closing(Store(path)) as store,
        TestClient(create_app(store, Settings(enrollment_token=ENROLL))) as client,
    ):
        token = register(client, ENROLL, uuid.uuid4().hex).json()["token"]
    with closing(open_db(path)) as db:
        db.execute("DROP TABLE computers")
        db.execute("ALTER TABLE session_bindings DROP COLUMN computer_id")
        db.execute("UPDATE schema_version SET version = 30")
        db.commit()
    with (
        closing(Store(path)) as store,
        TestClient(create_app(store, Settings(enrollment_token=ENROLL))) as client,
    ):
        assert client.get("/api/adapter/notices", headers=bearer(token)).status_code == 200
        assert store.list_computers(lambda _: None) == []
