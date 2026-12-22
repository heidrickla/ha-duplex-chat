"""Connecting a computer: the one-time code on the panel, the script a pasted command fetches, and the
computers connected so far.

The panel makes a code (`Codes`). The command it shows fetches a script from here with that code; the script
downloads the `duplex` program of this version, and `duplex connect` trades the code for a token of that
computer's own, which enrolls its sessions as the `enrollment_token` option does. The code is held in memory
only, works once and for `CODE_MINUTES`. Of the token the store keeps a hash.
"""

# No `from __future__ import annotations`: FastAPI resolves the dependency aliases from the annotations.

import hmac
import json
import re
import secrets
import threading
import time
import urllib.request
from collections import deque
from collections.abc import Callable
from importlib import resources
from typing import Annotated, Any
from urllib.parse import urlsplit

from fastapi import Depends, FastAPI, Request
from fastapi.responses import PlainTextResponse
from pydantic import BaseModel, ConfigDict, Field

from . import __version__
from .store import Actor, Forbidden, Invalid, Store

CODE_MINUTES = 10
CODE = r"^[A-Za-z0-9_-]{16,64}$"
HOST_RE = re.compile(r"([A-Za-z0-9._-]{1,253}|\[[0-9A-Fa-f:.]{2,45}\])(:[0-9]{1,5})?")
WRONG_LIMIT, WRONG_WINDOW = 10, 60.0  # wrong codes answered in one window, for each address they come from
PORT = 8790
DISCONNECT_FIRST = "This computer's access has ended. Get a new command on the Computers page and run that"

SCRIPTS = {
    name: resources.files("duplex_broker").joinpath("static", name).read_text(encoding="utf-8")
    for name in ("connect.sh", "connect.ps1")
}


class Codes:
    """The one code that is out. A new one replaces it, so a command left on a screen stops working."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._code = ""
        self._until = 0.0
        self.address = ""  # where the computer reaches the broker, for the command the panel shows
        self._wrong: deque[tuple[float, str]] = deque(maxlen=1000)

    def new(self, address: str) -> None:
        with self._lock:
            self._code, self.address = secrets.token_urlsafe(18), address
            self._until = time.time() + CODE_MINUTES * 60

    def current(self) -> tuple[str, float] | None:
        """(the code, when it ends) while it can still be used."""
        with self._lock:
            return (self._code, self._until) if self._code and time.time() < self._until else None

    def take(self, code: str, peer: str) -> None:
        """Uses the code up, or says why not. A guesser is held up alone, so nobody else can keep a right
        code from working."""
        now = time.time()
        with self._lock:
            recent = sum(who == peer and now - when < WRONG_WINDOW for when, who in self._wrong)
            if recent >= WRONG_LIMIT:
                raise Forbidden("Too many wrong codes. Wait a minute, then run the command again")
            right = hmac.compare_digest(self._code.encode(), code.encode())
            if not (self._code and now < self._until and right):
                self._wrong.append((now, peer))
                raise Forbidden(
                    "This command was already used or is too old. Get a new one on the Computers page"
                    " and run that"
                )
            self._code = ""


def script(windows: bool, action: str, url: str, code: str, releases: str) -> str:
    """The script a pasted command runs. The caller has checked `url` and `code`: neither holds a quote."""
    args = f"'{url}' '{code}'" if action == "connect" else ""
    text = SCRIPTS["connect.ps1" if windows else "connect.sh"]
    for marker, value in (
        ("@ACTION@", action),
        ("@VERSION@", __version__),
        ("@RELEASE@", f"{releases}/v{__version__}"),
        ("@ARGS@", args),
    ):
        text = text.replace(marker, value)
    return text


def connect_commands(address: str, code: str) -> dict[str, str]:
    """The one line to paste, for each kind of computer."""
    return {
        "shell": f'curl -fsS "http://{address}/connect?code={code}" | sh',
        "powershell": f'irm "http://{address}/connect.ps1?code={code}" | iex',
    }


def disconnect_commands(address: str) -> dict[str, str]:
    return {
        "shell": f'curl -fsS "http://{address}/disconnect" | sh',
        "powershell": f'irm "http://{address}/disconnect.ps1" | iex',
    }


def clean_address(typed: str, port: int) -> str:
    """host:port from what a person typed or pasted. Home Assistant's own port is not the broker's."""
    text = typed.strip().rstrip("/")
    pasted = re.fullmatch(r"https?://([^/?#]+).*", text)
    if pasted or text.endswith(":8123"):
        text = re.sub(r":[0-9]+$", "", pasted[1] if pasted else text)
    if not HOST_RE.fullmatch(text):
        raise Invalid("That is not an address. Use a name or an IP address, for example 192.0.2.10")
    return text if re.search(r":[0-9]+$", text) else f"{text}:{port}"


Supervisor = Callable[[str], Any]


def supervisor(token: str) -> Supervisor:
    """Reads one Supervisor path with the add-on's own token."""

    def get(path: str) -> Any:
        request = urllib.request.Request(
            "http://supervisor" + path, headers={"Authorization": f"Bearer {token}"}
        )
        with urllib.request.urlopen(request, timeout=5) as answer:
            return json.load(answer)

    return get


def _browser_host(header: str) -> str:
    """The host name in an `X-Forwarded-Host` value, without its port; empty when it is not a plain one."""
    host = header.split(",")[0].strip()
    if not HOST_RE.fullmatch(host):
        return ""
    return re.sub(r":[0-9]+$", "", host)


class Network:
    """Where a computer on the local network reaches the broker, as far as Home Assistant knows."""

    def __init__(self, get: Supervisor | None) -> None:
        self._get = get

    def port(self) -> int | None:
        """The host port the add-on's 8790 is published on; None when the person turned it off."""
        if self._get is None:
            return PORT
        try:
            port = self._get("/addons/self/info")["data"]["network"]["8790/tcp"]
            return None if port is None else int(port)
        except (OSError, ValueError, KeyError, TypeError):
            return PORT

    def host(self, browser: str) -> str:
        """The name the browser uses, unless that is Home Assistant's address from outside, where the
        broker's port does not answer."""
        inside = outside = ""
        if self._get is not None:
            try:
                config = self._get("/core/api/config")
                outside, inside = (
                    urlsplit(config.get(key) or "").hostname or "" for key in ("external_url", "internal_url")
                )
            except (OSError, ValueError, AttributeError):
                pass
        if browser and browser != outside and not browser.endswith(".ui.nabu.casa"):
            return browser
        return inside or "homeassistant.local"


class CommandIn(BaseModel):
    model_config = ConfigDict(extra="forbid")
    address: str = Field(max_length=300)


class ClaimIn(BaseModel):
    code: str = Field(pattern=CODE)
    name: str = Field(min_length=1, max_length=300)


def mount(
    app: FastAPI,
    store: Store,
    *,
    user: Callable[..., Actor],
    computer: Callable[[Request], str | None],
    network: Network,
    releases: str,
    polled_at: Callable[[str], float | None],
    wake: Callable[[list[str]], None],
) -> None:
    """The routes. `computer` answers which connected computer a request's bearer token belongs to, and
    `wake` has the open streams of sessions notice that their access ended."""
    codes = Codes()
    app.state.connect_codes = codes
    User = Annotated[Actor, Depends(user)]

    def end(computer_id: str) -> str:
        name, sessions = store.remove_computer(computer_id)
        wake(sessions)
        return name

    def page(request: Request) -> dict[str, Any]:
        """What the panel's Computers page shows. The one-time code is the only secret in it."""
        port, code = network.port(), codes.current()
        host = network.host(_browser_host(request.headers.get("x-forwarded-host", "")))
        address = codes.address if code else f"{host}:{port or PORT}"
        return {
            "address": address,
            "port_off": port is None,
            "minutes": CODE_MINUTES,
            "until": code[1] if code else None,
            "connect": connect_commands(address, code[0]) if code else None,
            "disconnect": disconnect_commands(address),
            "computers": store.list_computers(polled_at),
        }

    @app.get("/api/computers")
    def computers(request: Request, actor: User) -> dict[str, Any]:
        return page(request)

    @app.post("/api/computers/command")
    def computer_command(body: CommandIn, request: Request, actor: User) -> dict[str, Any]:
        """Makes a new one-time code; the last one stops working."""
        codes.new(clean_address(body.address, network.port() or PORT))
        return page(request)

    @app.delete("/api/computers/{computer_id}", status_code=204)
    def computer_disconnect(computer_id: str, actor: User) -> None:
        """Ends one computer's access and that of its sessions. Its conversations stay."""
        end(computer_id)

    def served(windows: bool, action: str, request: Request, code: str = "") -> PlainTextResponse:
        host = request.headers.get("host", "")
        if not HOST_RE.fullmatch(host) or (action == "connect" and not re.fullmatch(CODE, code)):
            return PlainTextResponse("copy the whole command from the Computers page\n", 400)
        text = script(windows, action, f"http://{host}", code, releases)
        return PlainTextResponse(text, headers={"cache-control": "no-store"})

    @app.get("/connect", include_in_schema=False)
    def connect_shell(request: Request, code: str = "") -> PlainTextResponse:
        return served(False, "connect", request, code)

    @app.get("/connect.ps1", include_in_schema=False)
    def connect_powershell(request: Request, code: str = "") -> PlainTextResponse:
        return served(True, "connect", request, code)

    @app.get("/disconnect", include_in_schema=False)
    def disconnect_shell(request: Request) -> PlainTextResponse:
        return served(False, "disconnect", request)

    @app.get("/disconnect.ps1", include_in_schema=False)
    def disconnect_powershell(request: Request) -> PlainTextResponse:
        return served(True, "disconnect", request)

    @app.post("/connect/claim", status_code=201)
    def claim(body: ClaimIn, request: Request) -> dict[str, Any]:
        """Trades the code for the computer's own token, answered once."""
        codes.take(body.code, request.client.host if request.client else "")
        name, token = store.add_computer(body.name)
        return {"name": name, "token": token}

    @app.get("/connect/computer")
    def this_computer(request: Request) -> dict[str, Any]:
        """The connected computer a token belongs to: what the installer checks a connection with."""
        found = computer(request)
        if found is None:
            raise Forbidden(DISCONNECT_FIRST)
        return {"name": store.computer_name(found), "version": __version__}

    @app.post("/connect/release")
    def release(request: Request) -> dict[str, Any]:
        """A computer ends its own access."""
        found = computer(request)
        if found is None:
            raise Forbidden(DISCONNECT_FIRST)
        return {"disconnected": end(found)}
