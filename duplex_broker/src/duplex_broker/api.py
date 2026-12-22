"""HTTP and WebSocket surface of the broker.

Two callers. The owner's browser arrives through Home Assistant ingress (authenticated by HA; only the
Supervisor's proxy address is trusted) or, in development, as a browser paired with a one-time code.
Session adapters authenticate with the bearer token issued when they register, and register only with
the enrollment token; re-registering an active session also needs that binding's current token, or the
owner's release. Every write from a browser carries the CSRF token from GET /api/session, and a
WebSocket must present it before it is sent anything. Membership and routing are enforced by the store.
"""

# No `from __future__ import annotations`: FastAPI resolves the dependency aliases defined inside
# create_app from the annotations at definition time.

import asyncio
import hashlib
import hmac
import html
import logging
import re
import secrets
import time
import urllib.parse
from collections.abc import AsyncIterator, Mapping, Sequence
from contextlib import asynccontextmanager
from dataclasses import asdict, dataclass, field
from importlib import resources
from pathlib import Path
from typing import Annotated, Any, Literal, Self

from fastapi import Depends, FastAPI, Query, Request, Response, WebSocket, WebSocketDisconnect
from fastapi.concurrency import run_in_threadpool
from fastapi.responses import HTMLResponse, JSONResponse, RedirectResponse
from pydantic import BaseModel, ConfigDict, Field, model_validator

from . import __version__, connect, flows, flows_api, handoffs, resume, runtime, search, spawns, tasks, waker
from .assist import DEFAULT_URL as ASSIST_URL
from .assist import AssistClient
from .connector import Connector, Resolve, Send, Unauthorized, admit, foreign_origin
from .ids import reply_id, shown_envelope, stored_id
from .ladder import Policy, late_read, record_taken, record_wake, take_rewake
from .ladder import sweep as ladder_sweep
from .model_member import ChatFn, ModelConfig, ModelMember, ToolChatFn
from .providers import RegistrationProvider
from .store import (
    DEFAULT_BINDING_IDLE_HOURS,
    DEFAULT_DELIVERY_GONE_HOURS,
    DEVICE_TOKEN_PREFIX,
    MAX_COLLABORATION_MINUTES,
    MAX_COLLABORATION_TURNS,
    ORCHESTRATOR_ROLE,
    OWNER_ONLY,
    SCHEMA_VERSION,
    Actor,
    Binding,
    BrokerError,
    Declared,
    DeliveryState,
    Device,
    DiscoveryState,
    Event,
    Forbidden,
    Invalid,
    Mode,
    NotFound,
    Store,
    TooManyRequests,
    adapter_behind,
    utc_iso,
)

UNSAFE = frozenset({"POST", "PUT", "PATCH", "DELETE"})
SESSION_COOKIE = "duplex_session"
STATUS = {
    "not_found": 404,
    "forbidden": 403,
    "conflict": 409,
    "invalid": 422,
    "mode_unsupported": 422,
    "tasks_unsupported": 422,
    "no_recipient": 422,
    "too_many_requests": 429,
    "stopped": 409,
    "unauthenticated": 401,
    "gone": 410,
}
PAIRING_LOCKOUT = (5, 60.0)  # failures, seconds
# The owner's status page. It holds no data: it reads /api/status and the conversation events by relative
# path, so it works under ingress, and from anywhere else those reads answer 401.
PANEL = resources.files("duplex_broker").joinpath("panel.html").read_text(encoding="utf-8")
# The shared airgap theme the panel links, vendored by `theme-sync copy`; served beside the page.
THEME_FILES = {
    "theme.css": "text/css; charset=utf-8",
    "theme.js": "text/javascript; charset=utf-8",
}
THEME = {
    name: resources.files("duplex_broker").joinpath("static", "airgap-theme", name).read_bytes()
    for name in THEME_FILES
}
log = logging.getLogger(__name__)
_reply_id = reply_id
_stored_id = stored_id


class Unauthenticated(BrokerError):
    code = "unauthenticated"


def _read_text(folder: Path | None, name: str) -> str:
    """An optional text file from the add-on's config folder; empty when absent or unreadable."""
    if folder is None:
        return ""
    try:
        return (folder / name).read_text(encoding="utf-8").strip()
    except OSError:
        return ""


@dataclass
class Settings:
    owner: str = "owner"
    owner_name: str = "Owner"
    connector_title: str = "ChatGPT"
    user_auth: Literal["ingress", "pairing"] = "pairing"
    pairing_code: str = ""
    enrollment_token: str = ""
    services: dict[str, str] = field(default_factory=dict)  # name -> bearer token of a named service
    waker_token: str = ""  # the waker's bearer token; empty turns its routes off (404)
    waker_grace: float = waker.LIVE_SECONDS  # seconds after a start in which every binding counts as live
    spawn_requires_owner: bool = False  # a session's spawn request waits for the owner's approval
    trusted_proxies: frozenset[str] = frozenset({"172.30.32.2"})
    subscriber_queue: int = 1000
    stream_ping: float = 25.0  # seconds between pings on an idle adapter stream
    device_token_grace: float = 300.0
    collaboration_sweep: float = 15.0  # seconds between deadline checks, collaborations and the wake ladder
    wake_timeout: float = 300.0
    rewake_interval: float = 300.0
    rewake_limit: int = 3
    hold_after: int = 2
    binding_idle_hours: int = DEFAULT_BINDING_IDLE_HOURS
    delivery_gone_hours: int = DEFAULT_DELIVERY_GONE_HOURS
    model_url: str = ""  # an OpenAI-compatible base URL; empty turns the model member off
    model_name: str = ""
    model_tools_name: str = ""  # the model used with actions; the chat model when empty
    model_member_title: str = "Assistant"
    model_timeout: float = 90.0
    model_no_thinking: bool = False  # send chat_template_kwargs; strict OpenAI-compatible servers reject it
    model_chat: ChatFn | None = None  # a test double for the model call
    model_actions: bool = False  # run the tool calls the model returns through Assist, unapproved
    model_assist_url: str = ASSIST_URL
    model_assist_token: str = ""  # the add-on's SUPERVISOR_TOKEN
    model_assist: AssistClient | None = None  # a test double for Assist
    model_tool_chat: ToolChatFn | None = None  # a test double for the model call with tools
    config_dir: Path | None = None  # the add-on's own config folder: model-prompt.md, connector-guide.md
    csrf_secret: str = field(default_factory=lambda: secrets.token_urlsafe(32))
    # The ChatGPT connector (connector.py): the public origin it is reached at; empty turns it off.
    connector_url: str = ""
    connector_origins: frozenset[str] = frozenset()  # browser origins /mcp accepts; none by default
    connector_send: Send | None = None  # test doubles for the webhook POST, its challenge and DNS
    connector_challenge: Any = None
    connector_resolve: Resolve | None = None
    # Connecting a computer (connect.py): where the duplex program's releases are, and a test double for the
    # Supervisor, which knows the published port and Home Assistant's addresses.
    releases_url: str = "https://github.com/heidrickla/ha-duplex-chat/releases/download"
    supervisor: connect.Supervisor | None = None
    # Runtime breaches (runtime.py): the workspace folder of each provider's orchestrator sessions, which a
    # breach of the other runtime is flagged to first, and where the adapter's source is named in a flag.
    breach_orchestrators: dict[str, str] = field(default_factory=dict)
    breach_repository: str = "heidrickla/ha-duplex-chat"


@dataclass
class Readiness:
    """Whether every port the broker serves is bound. Each listener counts itself in when it is built and
    again when its socket is listening; the broker is ready when the two counts match."""

    listeners: int = 0
    bound: int = 0

    @property
    def ready(self) -> bool:
        return self.listeners > 0 and self.bound >= self.listeners


@dataclass
class _Pairing:
    sessions: dict[str, str] = field(default_factory=dict)  # sha256(session token) -> csrf
    failures: dict[str, list[float]] = field(default_factory=dict)  # client address -> failure times


def _sha(value: str) -> str:
    return hashlib.sha256(value.encode()).hexdigest()


def _same(a: str, b: str) -> bool:
    return hmac.compare_digest(a.encode(), b.encode())


def _public_binding(binding: Binding, highest: str, *, expired: bool = False) -> dict[str, Any]:
    """A binding with whether its adapter is older than the newest live adapter."""
    return {**asdict(binding), "adapter_behind": adapter_behind(binding, highest), "expired": expired}


# A declared value as a header carries it (the estate-id rule): trimmed, at most 128 characters, anything
# outside [A-Za-z0-9:._-] replaced, so a stored or shown value is always one plain token.
DECLARED_MAX = 128
DECLARED_UNSAFE = re.compile(r"[^A-Za-z0-9:._-]")


def _declared_value(raw: str | None) -> str | None:
    return DECLARED_UNSAFE.sub("_", (raw or "").strip()[:DECLARED_MAX]) or None


def declared(headers: Mapping[str, str]) -> Declared | None:
    """What a caller's Estate-Client and Estate-Orch headers declare; none without a client."""
    client = _declared_value(headers.get("estate-client"))
    return None if client is None else Declared(client, _declared_value(headers.get("estate-orch")))


def _public_event(event: Event) -> dict[str, Any]:
    return asdict(event)


def _iso_or_none(at: float | None) -> str | None:
    return None if at is None else utc_iso(at)


# Request bodies


class RetireIdleIn(BaseModel):
    days: int = Field(ge=1)
    binding_ids: list[str]


class GroupIn(BaseModel):
    title: str = Field(min_length=1, max_length=200)
    mode: Mode = "user_directed"


class DirectIn(BaseModel):
    binding_id: str


class MemberIn(BaseModel):
    binding_id: str


class RoleAssignmentIn(BaseModel):
    model_config = ConfigDict(extra="forbid")
    binding_id: Annotated[str, Field(min_length=1, max_length=100)] | None


class RoleTransferIn(BaseModel):
    model_config = ConfigDict(extra="forbid")
    binding_id: str = Field(min_length=1, max_length=100)


SendMode = Literal["auto", "queue", "steer", "restart"]


class MessageIn(BaseModel):
    client_message_id: str = Field(min_length=1, max_length=200)
    text: str
    recipients: list[str] | None = None
    parent_id: str | None = None
    mode: SendMode = "auto"


class ServiceNoticeIn(BaseModel):
    binding_id: str = Field(min_length=1, max_length=100)
    client_message_id: str = Field(min_length=1, max_length=200)
    text: str = Field(min_length=1, max_length=500)


class ServiceRequestIn(BaseModel):
    """A service request addressed by an exact binding ID or by the legacy name lookup."""

    to: str | None = Field(default=None, min_length=1, max_length=200)
    binding_id: str | None = Field(default=None, min_length=1, max_length=100)
    client_message_id: str = Field(min_length=1, max_length=200)
    text: str = Field(min_length=1, max_length=500)

    @model_validator(mode="after")
    def one_address(self) -> Self:
        fields = self.model_fields_set & {"to", "binding_id"}
        if len(fields) != 1 or (self.to is None and self.binding_id is None):
            raise ValueError("supply exactly one of to or binding_id")
        return self


class RecoverIn(BaseModel):
    """A session whose adapter lost its token, named as its registration names it."""

    provider: RegistrationProvider
    native_id: str = Field(min_length=1, max_length=500)


class AdapterMessageIn(MessageIn):
    conversation_id: str


class ControlIn(BaseModel):
    action: Literal["pause", "resume", "stop"]


class ModeIn(BaseModel):
    mode: Literal["user_directed", "consult"]


class CollaborationIn(BaseModel):
    objective: str = Field(min_length=1, max_length=2000)
    max_turns: int = Field(default=6, ge=1, le=MAX_COLLABORATION_TURNS)
    minutes: float = Field(default=10, gt=0, le=MAX_COLLABORATION_MINUTES)


class PairIn(BaseModel):
    code: str


class EnrollIn(BaseModel):
    pairing_code: str
    device_name: str = Field(default="phone", max_length=64)


class BuiltAgainstIn(BaseModel):
    version: str = Field(max_length=40)
    reviewed: str = Field(default="", max_length=40)
    notes: str = Field(default="", max_length=1000)


Name = Annotated[str, Field(max_length=40)]


class AdapterIn(BaseModel):
    """What a session adapter says it is: its version, checkout commit, the releases it was built against
    and the runtime it found. Unknown keys are ignored, so a newer adapter still registers."""

    version: str = Field(min_length=1, max_length=40)
    commit: str = Field(default="unknown", max_length=64)
    built_against: dict[Name, BuiltAgainstIn] = Field(default_factory=dict, max_length=8)
    runtime: dict[Name, Annotated[str, Field(max_length=100)]] = Field(default_factory=dict, max_length=8)
    claude_frontend: Name | None = None
    # Probe results by clause, each a verdict or {"verdict", "evidence"}; read leniently (runtime.registered)
    # so no contract content refuses a registration.
    contract: dict[str, Any] = Field(default_factory=dict, max_length=64)


class RegisterIn(BaseModel):
    provider: RegistrationProvider  # "model" is the broker's own member
    native_id: str = Field(min_length=1, max_length=500)
    title: str = Field(min_length=1, max_length=200)
    workspace: str = Field(max_length=1000)
    endpoint_ref: str = Field(max_length=1000)
    capabilities: dict[str, Any]
    current_token: str = Field(default="", max_length=200, repr=False)
    adapter: AdapterIn | None = None  # absent from adapters before versioning


class StateIn(BaseModel):
    state: DeliveryState
    native_turn_id: str | None = None
    reason: str | None = Field(default=None, max_length=500)


class TurnIn(BaseModel):
    """What the adapter sees of its session's turn. `waiting_for` is a kind of wait, checked by the store."""

    state: Literal["busy", "idle", "waiting", "unknown"]
    waiting_for: str | None = Field(default=None, max_length=200)
    # Raised by the adapter with every reading it sends and reset by its registration; an older or equal
    # reading is not applied.
    seq: int = Field(ge=1, le=2**53)


class TitleIn(BaseModel):
    """A session's title as its runtime names it now, already in its normal form (`ids.title_problem`)."""

    title: str = Field(min_length=1, max_length=200)


class NoticeIn(BaseModel):
    """Whether a Codex adapter has its one wake line outstanding: queued in the thread or taken by a turn
    that has not read yet."""

    pending: bool


class ClaimIn(BaseModel):
    """What an adapter sends with a claim: its current turn state, so a lost turn report cannot stand, and,
    for one that wakes by a notice, whether that notice is outstanding."""

    turn: TurnIn | None = None
    notice: NoticeIn | None = None
    # A GUI binding has no unattended wake; it claims only during a guarded tool call.
    pull: bool = False


class TaskIn(BaseModel):
    to: str = Field(min_length=1, max_length=500)  # a session id or its exact title
    task: str = Field(min_length=1, max_length=20000)
    done_when: str = Field(min_length=1, max_length=2000)
    parent_task_id: str | None = Field(default=None, max_length=100)
    mode: SendMode = "auto"


class KeyedTaskIn(TaskIn):
    idempotency_key: str = Field(min_length=1, max_length=200, pattern=r"\S")


class CancelIn(BaseModel):
    reason: str | None = Field(default=None, max_length=1000)


class ReportIn(BaseModel):
    outcome: Literal["done", "failed"]
    result: str = Field(min_length=1, max_length=50000)


class QuestionIn(BaseModel):
    question: str = Field(min_length=1, max_length=4000)


class AnswerIn(BaseModel):
    answer: str = Field(min_length=1, max_length=20000)


class LimitIn(BaseModel):
    """One usage-limit failure an adapter found in its session's transcript. `matched` is the matched signal
    only; the store keeps its first 300 characters."""

    run_id: str = Field(min_length=1, max_length=200, pattern=r"^[A-Za-z0-9._-]+$")
    source: Literal["claude-transcript", "codex-rollout"]
    matched: str = Field(max_length=5000)
    failed_at: float
    reset_at: float


class RuntimeIn(BaseModel):
    """An adapter's run-time verdict on one clause of its runtime. A breach names the delivery whose wake
    failed, if any, which goes back to the queue while the breach holds the session."""

    clause: str = Field(min_length=1, max_length=60)
    verdict: Literal["pass", "breach", "fault"]
    evidence: dict[str, Any] = Field(default_factory=dict)
    delivery_id: str | None = Field(default=None, max_length=100)


class UnboundIn(BaseModel):
    """A probe breach from an adapter that cannot bind, so has no adapter token. Its versions and clause
    are checked by `Runtime.unbound`."""

    provider: Literal["claude", "codex", "grok"]
    runtime_version: str = Field(max_length=100)
    adapter_version: str = Field(max_length=100)
    clause: str = Field(min_length=1, max_length=60)
    verdict: Literal["breach"]
    evidence: dict[str, Any] = Field(default_factory=dict)


class SkipIn(BaseModel):
    reason: str = Field(default="answered", min_length=1, max_length=300)


class WakerStartIn(BaseModel):
    report_id: str = Field(min_length=3, max_length=120)  # `<request id>:<n>`, the same on every retry
    ok: bool
    route: str = Field(min_length=1, max_length=80)
    detail: str = Field(default="", max_length=300)


class SpawnIn(BaseModel):
    host: str = Field(min_length=1, max_length=63)
    runtime: Literal["claude", "codex"]
    workspace: str = Field(min_length=1, max_length=1000)
    task: str = Field(min_length=1, max_length=spawns.MAX_TASK)
    done_when: str | None = Field(default=None, max_length=spawns.MAX_DONE_WHEN)
    model: str | None = Field(default=None, max_length=80)
    title: str | None = Field(default=None, max_length=200)


class WakerHostIn(BaseModel):
    host: str = Field(min_length=1, max_length=63)


class WakerPollIn(WakerHostIn):
    policy: dict[str, Any] = Field(default_factory=dict)  # what the waker's policy allows, shown to the owner


class WakerFailIn(WakerHostIn):
    reason: str = Field(min_length=1, max_length=500)


class WakerStartedIn(WakerHostIn):
    pid: int = Field(ge=1, le=2**31)


class WakerEndedIn(WakerHostIn):
    how: Literal["released", "idle", "lifetime", "exited", "lost"]
    detail: str = Field(default="", max_length=300)


class WakeIn(BaseModel):
    attempt: int = Field(ge=1)
    ok: bool
    error: str | None = Field(default=None, max_length=1000)


class RedirectIn(BaseModel):
    to: str = Field(min_length=1)
    expected_state: DeliveryState


# Live events


@dataclass(eq=False)
class _Subscriber:
    actor: Actor
    queue: asyncio.Queue[Event]
    conversations: set[str] = field(default_factory=set)
    last_sent: dict[str, int] = field(default_factory=dict)
    lock: asyncio.Lock = field(default_factory=asyncio.Lock)
    overflow: bool = False


class Hub:
    """Fans committed store events out to WebSocket subscribers, per authorised conversation."""

    def __init__(self, loop: asyncio.AbstractEventLoop) -> None:
        self._loop = loop
        self._subscribers: set[_Subscriber] = set()
        self._nudges: dict[str, set[asyncio.Event]] = {}  # binding id -> its open adapter streams

    def watch(self, binding_id: str) -> asyncio.Event:
        nudge = asyncio.Event()
        self._nudges.setdefault(binding_id, set()).add(nudge)
        return nudge

    def unwatch(self, binding_id: str, nudge: asyncio.Event) -> None:
        streams = self._nudges.get(binding_id, set())
        streams.discard(nudge)
        if not streams:
            self._nudges.pop(binding_id, None)

    def watching(self, binding_id: str) -> bool:
        return bool(self._nudges.get(binding_id))

    def wake(self, binding_ids: Sequence[str]) -> None:
        """Has each open stream of these sessions look again, from any thread."""

        def nudge() -> None:
            for binding_id in binding_ids:
                for stream in self._nudges.get(binding_id, ()):
                    stream.set()

        self._loop.call_soon_threadsafe(nudge)

    def on_events(self, events: Sequence[Event]) -> None:
        self._loop.call_soon_threadsafe(self._fanout, list(events))

    def add(self, subscriber: _Subscriber) -> None:
        self._subscribers.add(subscriber)

    def remove(self, subscriber: _Subscriber) -> None:
        self._subscribers.discard(subscriber)

    def _fanout(self, events: list[Event]) -> None:
        # Every delivery and wake event names its binding: that binding's adapter has something to claim.
        for event in events:
            for nudge in self._nudges.get(str(event.payload.get("binding_id", "")), ()):
                nudge.set()
        for subscriber in self._subscribers:
            for event in events:
                if event.conversation_id not in subscriber.conversations:
                    continue
                try:
                    subscriber.queue.put_nowait(event)
                except asyncio.QueueFull:
                    subscriber.overflow = True


def create_app(store: Store, settings: Settings) -> FastAPI:
    store.connector_title = settings.connector_title
    store.owner_name = settings.owner_name
    pairing = _Pairing()
    readiness = Readiness()
    started_at = time.time()
    # Polls and streams keep exact contact in memory and persist a heartbeat at most every five minutes.
    polled_at: dict[str, float] = {}
    warned_notify: set[str] = set()  # services told once in the log that notify is an alias
    policy = Policy(
        settings.wake_timeout, settings.rewake_interval, settings.rewake_limit, settings.hold_after
    )
    store.ladder_window = policy.window  # a request's deadline reads the ladder's close

    def streaming(binding_id: str) -> bool:
        hub: Hub | None = getattr(app.state, "hub", None)
        return hub is not None and hub.watching(binding_id)

    breaches = runtime.Runtime(
        store, streaming, polled_at.get, settings.breach_orchestrators, settings.breach_repository
    )

    def seen(binding_id: str, hub: Hub | None = None) -> dict[str, Any]:
        """When a recipient's adapter was last heard from, so a sender can tell a live session from a gone
        one. An open stream is now; a poll since this broker started is exact; otherwise heartbeat_at, the
        registration or a claim before it, is all there is."""
        if hub is not None and hub.watching(binding_id):
            return {"last_seen": time.time(), "seen_by": "stream"}
        polled = polled_at.get(binding_id)
        if polled is not None:
            return {"last_seen": polled, "seen_by": "poll"}
        return {"last_seen": store.get_binding(binding_id).heartbeat_at, "seen_by": "heartbeat"}

    for service in settings.services:
        if service == store.owner:
            raise ValueError(f"service name {service!r} is the owner's id")
    connector: Connector | None = None
    if settings.connector_url:
        connector = Connector(
            store,
            settings.connector_url,
            store.owner,
            check_code=lambda code, client: _check_code(code, client),
            heard=lambda binding_id: polled_at.__setitem__(binding_id, time.time()),
            seen=lambda binding_id: seen(binding_id, getattr(app.state, "hub", None)),
            owner_name=settings.owner_name,
            guide_file=settings.config_dir / "connector-guide.md" if settings.config_dir else None,
            allowed_origins=settings.connector_origins,
        )
        if settings.connector_send is not None:
            connector.send = settings.connector_send
        if settings.connector_challenge is not None:
            connector.challenge = settings.connector_challenge
        if settings.connector_resolve is not None:
            connector.resolve = settings.connector_resolve

    @asynccontextmanager
    async def lifespan(app: FastAPI) -> AsyncIterator[None]:
        hub = Hub(asyncio.get_running_loop())
        app.state.hub = hub
        unsubscribe = store.subscribe(hub.on_events)
        sweeper = asyncio.create_task(_sweep())
        delivering: asyncio.Task[None] | None = None
        if connector is not None:
            chatgpt = await run_in_threadpool(connector.binding)
            delivering = asyncio.create_task(connector.run(hub.watch(chatgpt.id)))
        model: asyncio.Task[None] | None = None
        unwake = None
        if settings.model_url or settings.model_chat:
            loop = asyncio.get_running_loop()
            wake = asyncio.Event()

            def _wake(_events: Sequence[Event]) -> None:
                loop.call_soon_threadsafe(wake.set)

            unwake = store.subscribe(_wake)
            config = ModelConfig(
                settings.model_url,
                settings.model_name,
                settings.model_timeout,
                tools_model=settings.model_tools_name or settings.model_name,
                title=settings.model_member_title,
                owner_name=settings.owner_name,
                extra_prompt=_read_text(settings.config_dir, "model-prompt.md"),
                no_thinking=settings.model_no_thinking,
            )
            assist = settings.model_assist
            if assist is None and settings.model_actions and settings.model_assist_token:
                assist = AssistClient(settings.model_assist_url, settings.model_assist_token)
            member = ModelMember(store, config, settings.model_chat, assist, settings.model_tool_chat)
            model = asyncio.create_task(member.run(wake))
        try:
            yield
        finally:
            sweeper.cancel()
            if delivering is not None:
                delivering.cancel()
            if model is not None:
                model.cancel()
            if unwake is not None:
                unwake()
            unsubscribe()

    async def _sweep() -> None:
        """Stop collaborations at their deadline even when no session posts, walk the wake ladder, end
        service requests past their answer deadline, and end deliveries to sessions gone past the delivery
        window."""
        while True:
            await asyncio.sleep(settings.collaboration_sweep)
            try:
                await run_in_threadpool(handoffs.sweep, store)
            except Exception:
                log.exception("session handoff sweep failed")
            try:
                await run_in_threadpool(store.expire_collaborations)
            except Exception:
                log.exception("collaboration sweep failed")
            try:
                await run_in_threadpool(ladder_sweep, store, policy, store.owner)
            except Exception:
                log.exception("wake ladder sweep failed")
            try:
                await run_in_threadpool(store.expire_requests)
            except Exception:
                log.exception("request deadline sweep failed")
            try:
                await run_in_threadpool(store.close_gone_deliveries)
            except Exception:
                log.exception("gone-session delivery sweep failed")
            try:
                await run_in_threadpool(resume.sweep, store)
            except Exception:
                log.exception("usage-limit resume sweep failed")
            try:
                await run_in_threadpool(breaches.sweep)
            except Exception:
                log.exception("runtime breach sweep failed")
            try:
                await run_in_threadpool(flows.sweep, store)
            except Exception:
                log.exception("flow sweep failed")
            try:
                await run_in_threadpool(spawns.sweep, store)
            except Exception:
                log.exception("spawn sweep failed")

    app = FastAPI(
        title="duplex-chat broker",
        version=__version__,
        lifespan=lifespan,
        docs_url=None,
        redoc_url=None,
        openapi_url=None,
    )

    @app.exception_handler(BrokerError)
    async def broker_error(request: Request, exc: BrokerError) -> JSONResponse:
        headers = {"Retry-After": str(exc.retry_after)} if isinstance(exc, TooManyRequests) else None
        return JSONResponse(
            {"error": exc.code, "detail": str(exc)}, status_code=STATUS.get(exc.code, 500), headers=headers
        )

    # Authentication

    def _browser_csrf(cookies: dict[str, str], client_host: str | None) -> str:
        """The CSRF token of an authenticated browser, or Unauthenticated."""
        if settings.user_auth == "ingress":
            if client_host is None or client_host not in settings.trusted_proxies:
                raise Unauthenticated("requests must arrive through Home Assistant ingress")
            return settings.csrf_secret
        token = cookies.get(SESSION_COOKIE)
        csrf = pairing.sessions.get(_sha(token)) if token else None
        if csrf is None:
            raise Unauthenticated("pair this browser first")
        return csrf

    def _device_bearer(headers: Mapping[str, str]) -> Device | None:
        """A device token in the Authorization header, or None when there is none. A bearer token is
        never sent by a browser on its own, so requests carrying one need no CSRF token."""
        header = headers.get("authorization", "")
        token = header.removeprefix("Bearer ") if header.startswith("Bearer ") else ""
        if not token.startswith(DEVICE_TOKEN_PREFIX):
            return None
        return store.authenticate_device(token)

    def user(request: Request) -> Actor:
        if _device_bearer(request.headers) is not None:
            return Actor.user(store.owner)
        csrf = _browser_csrf(request.cookies, request.client.host if request.client else None)
        if request.method in UNSAFE and not _same(request.headers.get("x-csrf-token", ""), csrf):
            raise Forbidden("missing or wrong CSRF token")
        return Actor.user(store.owner)

    def device(request: Request) -> Device:
        found = _device_bearer(request.headers)
        if found is None:
            raise Unauthenticated("device bearer token required")
        return found

    def _check_pairing_code(code: str, request: Request) -> None:
        _check_code(code, request.client.host if request.client else "")

    def _check_code(code: str, client: str) -> None:
        """The lockout counts each client address on its own, so one sender cannot lock out the rest."""
        if not settings.pairing_code:
            raise Forbidden("pairing is disabled")
        now = time.monotonic()
        limit, window = PAIRING_LOCKOUT
        for address in list(pairing.failures):
            recent = [t for t in pairing.failures[address] if now - t < window]
            if recent:
                pairing.failures[address] = recent
            else:
                del pairing.failures[address]
        if len(pairing.failures.get(client, [])) >= limit:
            raise Forbidden("too many pairing attempts; wait a minute")
        if not _same(code, settings.pairing_code):
            pairing.failures.setdefault(client, []).append(now)
            raise Forbidden("wrong pairing code")

    def adapter(request: Request) -> Binding:
        header = request.headers.get("authorization", "")
        if not header.startswith("Bearer "):
            raise Unauthenticated("adapter bearer token required")
        binding = store.authenticate(header.removeprefix("Bearer "))
        return store.note_declared(binding, declared(request.headers))

    User = Annotated[Actor, Depends(user)]
    Adapter = Annotated[Binding, Depends(adapter)]
    OwnerDevice = Annotated[Device, Depends(device)]

    # Browser

    @app.get("/health")
    def health() -> dict[str, Any]:
        """Always 200, so a watchdog sees the process; `ready` says whether migrations have finished and every
        listener is bound."""
        schema = store.schema
        return {
            "ok": True,
            "version": __version__,
            "schema": schema,
            "ready": schema == SCHEMA_VERSION and readiness.ready,
        }

    @app.get("/", include_in_schema=False)
    def page() -> HTMLResponse:
        return HTMLResponse(PANEL, headers={"cache-control": "no-store"})

    @app.get("/airgap-theme/{name}", include_in_schema=False)
    def theme_file(name: str) -> Response:
        if name not in THEME:
            raise NotFound("no such theme file")
        return Response(THEME[name], media_type=THEME_FILES[name])

    @app.get("/api/status")
    def status(actor: User, days: Annotated[int, Query(ge=1, le=400)] = 90) -> dict[str, Any]:
        now = time.time()
        doc = store.status(now - days * 86400)
        for session in doc["sessions"]:
            session["polled_at"] = polled_at.get(session["id"])
        return {
            **doc,
            "owner_name": settings.owner_name,
            "version": __version__,
            "now": now,
            "started_at": started_at,
            "ladder": {
                "wake_timeout": policy.wake_timeout,
                "rewake_interval": policy.rewake_interval,
                "rewake_limit": policy.rewake_limit,
                "hold_after": policy.hold_after,
            },
            "model": {
                "enabled": bool(settings.model_url or settings.model_chat),
                "name": settings.model_name,
                "title": settings.model_member_title,
                "actions": settings.model_actions,
            },
        }

    @app.post("/api/pair")
    def pair(body: PairIn, request: Request, response: Response) -> dict[str, str]:
        if settings.user_auth != "pairing":
            raise Forbidden("browser pairing is disabled; use Home Assistant ingress")
        _check_pairing_code(body.code, request)
        token, csrf = secrets.token_urlsafe(32), secrets.token_urlsafe(32)
        pairing.sessions[_sha(token)] = csrf
        response.set_cookie(SESSION_COOKIE, token, httponly=True, samesite="strict", path="/")
        return {"csrf": csrf}

    @app.get("/api/session")
    def session(request: Request, actor: User) -> dict[str, str]:
        csrf = _browser_csrf(request.cookies, request.client.host if request.client else None)
        return {"owner": actor.id, "owner_name": settings.owner_name, "csrf": csrf}

    @app.post("/api/device/enroll", status_code=201)
    def enroll(body: EnrollIn, request: Request) -> dict[str, Any]:
        """A phone presents the pairing code once and keeps its own token."""
        _check_pairing_code(body.pairing_code, request)
        enrolled, token = store.enroll_device(body.device_name)
        return {"token": token, "id": enrolled.id, "label": enrolled.label}

    @app.post("/api/device/token/rotate")
    def rotate(me: OwnerDevice) -> dict[str, Any]:
        token = store.rotate_device_token(me.id, settings.device_token_grace)
        return {"token": token, "id": me.id, "grace_seconds": settings.device_token_grace}

    @app.get("/api/devices")
    def devices(actor: User) -> list[dict[str, Any]]:
        return [asdict(d) for d in store.list_devices()]

    @app.post("/api/devices/{device_id}/{switch}")
    def switch_device(device_id: str, switch: Literal["enable", "disable"], actor: User) -> dict[str, Any]:
        return asdict(store.set_device_disabled(device_id, switch == "disable"))

    @app.get("/api/tasks")
    def owner_tasks(
        actor: User, open_only: Annotated[int, Query(alias="open", ge=0, le=1)] = 1
    ) -> list[dict[str, Any]]:
        """Delegated tasks, newest last. open=1 keeps live ones and finished ones whose result is unread;
        open=0 lists every task."""
        return tasks.owner_tasks(store, bool(open_only))

    @app.get("/api/tasks/{task_id}")
    def owner_task(task_id: str, actor: User) -> dict[str, Any]:
        return tasks.owner_task(store, task_id)

    @app.post("/api/tasks/{task_id}/cancel")
    def owner_task_cancel(task_id: str, actor: User, body: CancelIn | None = None) -> dict[str, Any]:
        tasks.cancel(store, actor, task_id, body.reason if body else None)
        return tasks.owner_task(store, task_id)

    @app.get("/api/waker/starts")
    def owner_waker_starts(actor: User) -> list[dict[str, Any]]:
        """The waker's recent attempts to open a closed session, newest first."""
        return waker.recent_starts(store)

    @app.get("/api/spawns")
    def owner_spawns(
        actor: User, open_only: Annotated[int, Query(alias="open", ge=0, le=1)] = 0
    ) -> list[dict[str, Any]]:
        """Spawned workers, oldest first (the newest 200); open=1 keeps those not yet ended."""
        return spawns.list_for(store, actor, bool(open_only))

    @app.post("/api/spawns", status_code=201)
    def owner_spawn(body: SpawnIn, actor: User) -> dict[str, Any]:
        """The owner asks a host's waker for a worker; its task comes to the owner's direct conversation."""
        return spawns.create(store, actor, **body.model_dump(), requires_owner=False)

    @app.get("/api/spawn-hosts")
    def owner_spawn_hosts(actor: User) -> list[dict[str, Any]]:
        return spawns.hosts(store)

    @app.post("/api/spawns/{spawn_id}/approve")
    def owner_spawn_approve(spawn_id: str, actor: User) -> dict[str, Any]:
        return spawns.approve(store, actor, spawn_id)

    @app.post("/api/spawns/{spawn_id}/release")
    def owner_spawn_release(spawn_id: str, actor: User, body: CancelIn | None = None) -> dict[str, Any]:
        return spawns.release(store, actor, spawn_id, body.reason if body else None)

    @app.get("/api/limits")
    def owner_limits(actor: User) -> list[dict[str, Any]]:
        """Usage-limit resumes, newest first, with what became of each."""
        return resume.list_resumes(store)

    @app.get("/api/refusals")
    def refusals(actor: User) -> list[dict[str, Any]]:
        """What the broker refused in the last day and why, newest first."""
        return store.refusals()

    @app.get("/api/subscriptions")
    def subscriptions(actor: User) -> list[dict[str, Any]]:
        """The ChatGPT connector's MCP Events subscriptions: renewals and the last event each answered."""
        return [] if connector is None else connector.subscriptions()

    @app.get("/api/runtime/breaches")
    def runtime_breaches(
        actor: User, include_all: Annotated[int, Query(alias="all", ge=0, le=1)] = 0
    ) -> list[dict[str, Any]]:
        """Runtime-contract breaches, newest first: live ones (open or fixed), or every one with all=1."""
        return breaches.breaches(bool(include_all))

    @app.post("/api/runtime/breaches/{breach_id}/close")
    def runtime_breach_close(breach_id: str, actor: User) -> dict[str, Any]:
        return breaches.close(breach_id)

    @app.get("/api/runtime/floors")
    def runtime_floors(actor: User) -> list[dict[str, Any]]:
        """Adapter floors: a session on that runtime version whose adapter is below one is held."""
        return breaches.floors()

    @app.delete("/api/runtime/floors/{floor_id}", status_code=204)
    def runtime_floor_drop(floor_id: str, actor: User) -> None:
        breaches.drop_floor(floor_id)

    @app.get("/api/sessions")
    def sessions(
        actor: User,
        idle: bool = False,
        older_than_days: Annotated[int | None, Query(ge=1)] = None,
        expired: bool = False,
    ) -> list[dict[str, Any]]:
        highest = store.highest_adapter_version()
        state: DiscoveryState = "expired" if expired else "idle" if idle else "live"
        bindings = store.list_bindings(state=state, older_than_days=older_than_days)
        return [{**_public_binding(b, highest, expired=expired), "idle": state == "idle"} for b in bindings]

    @app.post("/api/sessions/retire-idle")
    def retire_idle(body: RetireIdleIn, actor: User) -> dict[str, list[str]]:
        return {"retired": store.retire_idle_bindings(actor, body.binding_ids, body.days)}

    def post_service_notice(name: str, body: ServiceNoticeIn, response: Response) -> dict[str, Any]:
        conversation, result = store.post_notice(
            name,
            body.binding_id,
            body.client_message_id,
            f"[{name} status data] " + " ".join(body.text.split()),
        )
        response.status_code = 201 if result.created else 200
        return {"conversation_id": conversation.id, "message_id": result.message.id, "kind": "notices"}

    @app.post("/api/service/{name}/notices", status_code=201)
    def service_notices(
        name: str, body: ServiceNoticeIn, request: Request, response: Response
    ) -> dict[str, Any]:
        """One restricted service posts status data into its notices conversation with a session. The session
        is not woken: it reads its notices on demand."""
        require_service(name, request)
        return post_service_notice(name, body, response)

    @app.post("/api/service/{name}/notify", status_code=201)
    def service_notice(
        name: str, body: ServiceNoticeIn, request: Request, response: Response
    ) -> dict[str, Any]:
        """The route before notices conversations, kept as an alias of `notices`: the notice goes to the same
        notices conversation and wakes nobody. Its answer says which route to use."""
        require_service(name, request)
        answer = post_service_notice(name, body, response)
        if name not in warned_notify:
            warned_notify.add(name)
            log.info("service %s posts through the old notify route; it is an alias of notices", name)
        return {**answer, "deprecated": f"use POST /api/service/{name}/notices"}

    @app.post("/api/service/{name}/requests", status_code=201)
    def service_requests(
        name: str, body: ServiceRequestIn, request: Request, response: Response
    ) -> dict[str, Any]:
        """One restricted service asks a session to act: a message in the service's direct conversation
        with it, delivered and woken for like any message. The session's reply there is the answer. A repeated
        client_message_id wakes nobody again and answers with the first request, its state and its answer."""
        require_service(name, request)
        address = body.binding_id if body.binding_id is not None else body.to
        assert address is not None
        record, created = store.post_request(
            name,
            address,
            body.client_message_id,
            f"[{name} request] " + " ".join(body.text.split()),
            exact_binding=body.binding_id is not None,
        )
        response.status_code = 201 if created else 200
        return record

    @app.get("/api/service/{name}/requests/{client_message_id}")
    def service_request(name: str, client_message_id: str, request: Request) -> dict[str, Any]:
        """A service's request by its key: its delivery's state and the session's answer, once given."""
        require_service(name, request)
        return store.request(name, client_message_id)

    def require_service(name: str, request: Request) -> None:
        """A named service's token, compared in constant time; an unknown name is refused as a wrong token."""
        token = settings.services.get(name, "")
        supplied = request.headers.get("authorization", "")
        if not token or not _same(supplied, f"Bearer {token}"):
            raise Unauthenticated(f"{name.replace('-', ' ')} token required")

    def require_waker(request: Request) -> None:
        """The waker's token, compared in constant time; with no token configured its routes do not exist."""
        if not settings.waker_token:
            raise NotFound("not found")
        supplied = request.headers.get("authorization", "")
        if not _same(supplied, f"Bearer {settings.waker_token}"):
            raise Unauthenticated("waker token required")

    def adapter_running(binding_id: str, hub: Hub) -> bool:
        """Whether a session's adapter is running: a stream open, a claim poll within the last 90 s, or this
        broker having started within them (the adapters have not yet had the chance to reconnect)."""
        now = time.time()
        if now - started_at < settings.waker_grace or hub.watching(binding_id):
            return True
        polled = polled_at.get(binding_id)
        return polled is not None and now - polled < waker.LIVE_SECONDS

    @app.get("/api/waker/requests")
    def waker_requests(request: Request) -> list[dict[str, Any]]:
        """Sessions the waker should start: a scheduled send waits queued for each and its adapter is not
        running."""
        require_waker(request)
        hub: Hub = request.app.state.hub
        return waker.requests(store, lambda binding_id: adapter_running(binding_id, hub))

    @app.post("/api/waker/requests/{request_id}/started", status_code=201)
    def waker_started(
        request_id: str, body: WakerStartIn, request: Request, response: Response
    ) -> dict[str, Any]:
        require_waker(request)
        kept, created = waker.record_start(
            store, request_id, body.report_id, body.ok, body.route, body.detail
        )
        if not created:
            response.status_code = 200  # a repeat of a report already taken
        return kept

    @app.post("/api/waker/spawns/poll")
    def waker_spawn_poll(body: WakerPollIn, request: Request) -> dict[str, Any]:
        """The spawn requests for the waker's own host, and the spawns that may have a worker there."""
        require_waker(request)
        return spawns.poll(store, body.host, body.policy)

    @app.post("/api/waker/spawns/{spawn_id}/claim")
    def waker_spawn_claim(spawn_id: str, body: WakerHostIn, request: Request) -> dict[str, Any]:
        """Take a request its policy allowed; the answer holds the worker's one-time registration token."""
        require_waker(request)
        view, token = spawns.claim(store, body.host, spawn_id)
        return {**view, "token": token}

    @app.post("/api/waker/spawns/{spawn_id}/failed")
    def waker_spawn_failed(spawn_id: str, body: WakerFailIn, request: Request) -> dict[str, Any]:
        require_waker(request)
        return spawns.fail(store, body.host, spawn_id, body.reason)

    @app.post("/api/waker/spawns/{spawn_id}/started")
    def waker_spawn_started(spawn_id: str, body: WakerStartedIn, request: Request) -> dict[str, Any]:
        require_waker(request)
        return spawns.started(store, body.host, spawn_id, body.pid)

    @app.post("/api/waker/spawns/{spawn_id}/ended")
    def waker_spawn_ended(spawn_id: str, body: WakerEndedIn, request: Request) -> dict[str, Any]:
        require_waker(request)
        return spawns.ended(store, body.host, spawn_id, body.how, body.detail)

    @app.get("/api/service/{name}/sessions")
    def service_sessions(name: str, request: Request) -> list[dict[str, Any]]:
        require_service(name, request)
        return [
            {"id": binding.id, "title": binding.title, "provider": binding.provider, "active": binding.active}
            for binding in store.list_bindings(state="live")
        ]

    @app.get(f"/api/service/{{name}}/roles/{ORCHESTRATOR_ROLE}")
    def service_orchestrator_role(name: str, request: Request) -> dict[str, Any]:
        require_service(name, request)
        return asdict(store.orchestrator_role())

    @app.get(f"/api/roles/{ORCHESTRATOR_ROLE}")
    def owner_orchestrator_role(actor: User) -> dict[str, Any]:
        return asdict(store.orchestrator_role())

    @app.post(f"/api/roles/{ORCHESTRATOR_ROLE}")
    def owner_assign_orchestrator_role(body: RoleAssignmentIn, actor: User) -> dict[str, Any]:
        return asdict(store.assign_orchestrator_role(actor, body.binding_id))

    @app.post(f"/api/adapter/roles/{ORCHESTRATOR_ROLE}/transfer")
    def adapter_transfer_orchestrator_role(body: RoleTransferIn, binding: Adapter) -> dict[str, Any]:
        return asdict(store.transfer_orchestrator_role(binding, body.binding_id))

    @app.post("/api/sessions/{binding_id}/release")
    def release(binding_id: str, actor: User) -> dict[str, Any]:
        binding = store.release_binding(actor, binding_id)
        return _public_binding(
            binding, store.highest_adapter_version(), expired=store.binding_expired(binding)
        )

    @app.post("/api/sessions/{binding_id}/retire")
    def retire(binding_id: str, actor: User) -> dict[str, Any]:
        return _public_binding(store.retire_binding(actor, binding_id), store.highest_adapter_version())

    # A request body keeps words from private conversations out of URL and proxy logs.
    @app.post("/api/messages/search")
    def search_messages(body: search.SearchIn, actor: User) -> dict[str, Any]:
        return search.messages(store, actor, body)

    @app.get("/api/conversations")
    def conversations(actor: User) -> list[dict[str, Any]]:
        return [asdict(c) for c in store.conversations_for(actor)]

    @app.post("/api/conversations", status_code=201)
    def create_group(body: GroupIn, actor: User) -> dict[str, Any]:
        return asdict(store.create_group(actor.id, body.title, body.mode))

    @app.post("/api/direct-conversations")
    def open_direct(body: DirectIn, actor: User) -> dict[str, Any]:
        return asdict(store.open_direct(actor.id, body.binding_id))

    def _detail(reader: Actor, conversation_id: str) -> dict[str, Any]:
        conversation = store.get_conversation(reader, conversation_id)
        collaboration = store.collaboration(reader, conversation_id)
        return {
            **asdict(conversation),
            # A service's direct conversation names its service, whose requests the session answers there.
            "service": conversation.owner if store.service_owned(conversation) else None,
            "members": [asdict(m) for m in store.member_details(reader, conversation_id)],
            "collaboration": asdict(collaboration) if collaboration else None,
        }

    @app.get("/api/conversations/{conversation_id}")
    def get_conversation(conversation_id: str, actor: User) -> dict[str, Any]:
        return {
            **_detail(actor, conversation_id),
            "last_event_seq": search.last_seq(store, actor, conversation_id),
        }

    @app.post("/api/conversations/{conversation_id}/mode")
    def set_mode(conversation_id: str, body: ModeIn, actor: User) -> dict[str, Any]:
        store.set_mode(actor, conversation_id, body.mode)
        return _detail(actor, conversation_id)

    @app.post("/api/conversations/{conversation_id}/collaboration")
    def start_collaboration(conversation_id: str, body: CollaborationIn, actor: User) -> dict[str, Any]:
        store.start_collaboration(actor, conversation_id, body.objective, body.max_turns, body.minutes)
        return _detail(actor, conversation_id)

    @app.delete("/api/conversations/{conversation_id}/collaboration")
    def stop_collaboration(conversation_id: str, actor: User) -> dict[str, Any]:
        store.stop_collaboration(actor, conversation_id)
        return _detail(actor, conversation_id)

    @app.post("/api/conversations/{conversation_id}/archive")
    def archive(conversation_id: str, actor: User) -> dict[str, Any]:
        return asdict(store.set_archived(actor, conversation_id, True))

    @app.post("/api/conversations/{conversation_id}/restore")
    def restore(conversation_id: str, actor: User) -> dict[str, Any]:
        return asdict(store.set_archived(actor, conversation_id, False))

    @app.post("/api/conversations/{conversation_id}/members", status_code=204)
    def add_member(conversation_id: str, body: MemberIn, actor: User) -> None:
        store.add_member(actor, conversation_id, body.binding_id)

    @app.post("/api/deliveries/{delivery_id}/redirect")
    def redirect(delivery_id: str, body: RedirectIn, actor: User, response: Response) -> dict[str, Any]:
        result = store.redirect(actor, delivery_id, body.to, body.expected_state)
        response.status_code = 201 if result.created else 200
        return asdict(result)

    @app.post("/api/conversations/{conversation_id}/messages")
    def post_message(
        conversation_id: str, body: MessageIn, actor: User, response: Response
    ) -> dict[str, Any]:
        result = store.post_message(
            actor,
            conversation_id,
            body.client_message_id,
            body.text,
            body.recipients,
            body.parent_id,
            body.mode,
        )
        response.status_code = 201 if result.created else 200
        posted = asdict(result)
        posted["message"].update(store.envelope(result.message))
        return posted

    @app.get("/api/messages/{message_id}")
    def owner_message(message_id: str, actor: User) -> dict[str, Any]:
        """One message with its envelope and each recipient's read state: when it first reached
        consumed or responded, or why it ended unread."""
        record = store.message_record(actor, message_id)
        return {
            "message": {**asdict(record.message), **store.envelope(record.message)},
            "seq": record.seq,
            "deliveries": [
                {
                    "delivery_id": v.delivery.id,
                    "binding_id": v.delivery.binding_id,
                    "to": v.recipient_title,
                    "state": v.delivery.state,
                    "read": v.read_at is not None,
                    "read_at": _iso_or_none(v.read_at),
                    "reason": v.delivery.reason,
                    "updated_at": utc_iso(v.updated_at),
                }
                for v in record.deliveries
            ],
        }

    @app.get("/api/conversations/{conversation_id}/events")
    def events(conversation_id: str, actor: User, after: int = 0, limit: int = 500) -> list[dict[str, Any]]:
        return [_public_event(e) for e in store.events_after(actor, conversation_id, after, min(limit, 1000))]

    @app.post("/api/conversations/{conversation_id}/control")
    def control(conversation_id: str, body: ControlIn, actor: User) -> dict[str, Any]:
        if store.service_owned(store.get_conversation(actor, conversation_id)):
            # A service's requests: stop and pause both stop them until resume.
            return asdict(store.stop_requests(actor, conversation_id, body.action != "resume"))
        if body.action == "stop":
            return {"cancelled": [asdict(d) for d in store.cancel_pending(actor, conversation_id)]}
        return asdict(store.set_paused(actor, conversation_id, body.action == "pause"))

    @app.websocket("/api/events")
    async def live(ws: WebSocket) -> None:
        """Replay then stream authorised conversations.

        A device connects with its bearer token in the Authorization header. A browser sends
        {"type": "hello", "csrf": ...} first. Then any number of
        {"type": "subscribe", "conversation_id": ..., "after": N}. A client too slow for the queue gets
        {"type": "resync_required"} and is closed; it reconnects with its cursors.
        """
        await ws.accept()
        try:
            if await run_in_threadpool(_device_bearer, ws.headers) is None:
                csrf = _browser_csrf(dict(ws.cookies), ws.client.host if ws.client else None)
                hello = await ws.receive_json()
                if (
                    not isinstance(hello, dict)
                    or hello.get("type") != "hello"
                    or not _same(str(hello.get("csrf", "")), csrf)
                ):
                    raise Forbidden("send hello with the CSRF token first")
        except BrokerError as exc:
            await ws.send_json({"type": "error", "error": exc.code, "detail": str(exc)})
            await ws.close(code=4403)
            return
        actor = Actor.user(store.owner)
        hub: Hub = ws.app.state.hub
        subscriber = _Subscriber(actor, asyncio.Queue(maxsize=settings.subscriber_queue))
        hub.add(subscriber)
        sender = asyncio.create_task(_send_live(ws, subscriber))
        try:
            await ws.send_json({"type": "ready"})
            while True:
                request = await ws.receive_json()
                if not isinstance(request, dict) or request.get("type") != "subscribe":
                    await ws.send_json({"type": "error", "error": "invalid", "detail": "unknown request"})
                    continue
                await _subscribe(
                    ws, subscriber, str(request.get("conversation_id", "")), int(request.get("after", 0))
                )
        except WebSocketDisconnect:
            pass
        finally:
            hub.remove(subscriber)
            sender.cancel()

    async def _subscribe(ws: WebSocket, subscriber: _Subscriber, conversation_id: str, after: int) -> None:
        async with subscriber.lock:
            try:
                await run_in_threadpool(store.get_conversation, subscriber.actor, conversation_id)
            except BrokerError as exc:
                await ws.send_json(
                    {
                        "type": "error",
                        "error": exc.code,
                        "detail": str(exc),
                        "conversation_id": conversation_id,
                    }
                )
                return
            subscriber.conversations.add(conversation_id)
            cursor = max(after, subscriber.last_sent.get(conversation_id, 0))
            while True:
                page = await run_in_threadpool(
                    store.events_after, subscriber.actor, conversation_id, cursor, 500
                )
                for event in page:
                    await ws.send_json({"type": "event", "event": _public_event(event)})
                    cursor = event.seq
                if len(page) < 500:
                    break
            subscriber.last_sent[conversation_id] = cursor
            await ws.send_json({"type": "subscribed", "conversation_id": conversation_id, "seq": cursor})

    async def _send_live(ws: WebSocket, subscriber: _Subscriber) -> None:
        while True:
            event = await subscriber.queue.get()
            async with subscriber.lock:
                if subscriber.overflow:
                    await ws.send_json({"type": "resync_required"})
                    await ws.close(code=4409)
                    return
                if event.seq <= subscriber.last_sent.get(event.conversation_id, 0):
                    continue
                await ws.send_json({"type": "event", "event": _public_event(event)})
                subscriber.last_sent[event.conversation_id] = event.seq

    # Adapters

    @app.websocket("/api/adapter/stream")
    async def adapter_stream(ws: WebSocket) -> None:
        """Push for one adapter: {"type": "nudge"} whenever an event names its binding, so it claims at
        once instead of polling, and {"type": "ping"} when idle. A nudge carries no content; the adapter
        claims through /api/adapter/claim as before. One nudge is sent on connect, for anything already
        waiting."""
        await ws.accept()
        header = ws.headers.get("authorization", "")
        try:
            if not header.startswith("Bearer "):
                raise Unauthenticated("adapter bearer token required")
            binding = await run_in_threadpool(store.authenticate, header.removeprefix("Bearer "))
        except BrokerError as exc:
            await ws.send_json({"type": "error", "error": exc.code, "detail": str(exc)})
            await ws.close(code=4401)
            return
        hub: Hub = ws.app.state.hub
        nudge = hub.watch(binding.id)
        nudge.set()
        try:
            await ws.send_json({"type": "ready", "ping_seconds": settings.stream_ping})
            while True:
                polled_at[binding.id] = time.time()
                binding = await run_in_threadpool(store.note_binding_contact, binding)
                kind = "nudge"
                try:
                    await asyncio.wait_for(nudge.wait(), timeout=settings.stream_ping)
                except TimeoutError:
                    kind = "ping"
                nudge.clear()
                if await run_in_threadpool(store.is_released, binding.id):
                    await ws.send_json({"type": "error", "error": "forbidden", "detail": "access ended"})
                    await ws.close(code=4401)
                    return
                await ws.send_json({"type": kind})
        except (WebSocketDisconnect, RuntimeError):
            pass
        finally:
            hub.unwatch(binding.id, nudge)

    def connected_computer(request: Request) -> str | None:
        """The id of the connected computer whose token the request carries."""
        return store.computer_of(request.headers.get("authorization", "").removeprefix("Bearer "))

    def require_enrollment(request: Request) -> str | None:
        """The option's token, or a connected computer's own; answers that computer's id."""
        header = request.headers.get("authorization", "")
        if settings.enrollment_token and _same(header, f"Bearer {settings.enrollment_token}"):
            return None
        computer = connected_computer(request)
        if computer is None:
            raise Unauthenticated("enrollment token required")
        return computer

    @app.post("/api/adapter/register", status_code=201)
    def register(body: RegisterIn, request: Request) -> dict[str, Any]:
        # A spawned worker registers with its spawn's one-time token in place of the enrollment token.
        header = request.headers.get("authorization", "")
        spawn = (
            spawns.for_token(store, header.removeprefix("Bearer ")) if header.startswith("Bearer ") else None
        )
        computer = None
        if spawn is None:
            computer = require_enrollment(request)
        else:
            spawns.check_registration(spawn, body.provider, body.native_id)
        contract = body.adapter.contract if body.adapter else {}
        binding, token = store.register_binding(
            body.provider,
            body.native_id,
            body.title,
            body.workspace,
            body.endpoint_ref,
            body.capabilities,
            current_token=body.current_token,
            adapter=body.adapter.model_dump(exclude={"contract"}, exclude_none=True)
            if body.adapter
            else None,
            identity=declared(request.headers),
            computer_id=computer,
            then=lambda db, previous, new: breaches.registered(db, previous, new, contract),
        )
        tasks.sync_observed(store, binding.id)  # registration resets the turn state a wait was read from
        if spawn is not None:
            spawns.link(store, spawn["id"], binding)
        return {
            "binding": _public_binding(binding, store.highest_adapter_version()),
            "token": token,
            "owner_name": settings.owner_name,  # adapters put it in the texts they give a session
            # The one actor of kind user: adapters take only its messages as the owner's.
            "owner_id": store.owner,
            # Adapters hold a broker below their floor to no service request (adapter contract).
            "broker_version": __version__,
            "proxy_only_supported": True,
        }

    @app.get("/api/adapter/binding")
    def own_binding(binding: Adapter) -> dict[str, Any]:
        """The adapter's own binding, with whether a newer adapter runs in another active session, the live
        runtime breaches on its runtime version, and what runtime hold, if any, keeps it from claiming."""
        return {
            **_public_binding(
                binding, store.highest_adapter_version(), expired=store.binding_expired(binding)
            ),
            "runtime_breaches": breaches.open_for(binding),
            "runtime_hold": breaches.hold_of(binding),
        }

    @app.post("/api/adapter/runtime")
    def adapter_runtime(body: RuntimeIn, binding: Adapter) -> dict[str, Any]:
        """A run-time verdict on one clause: a breach opens or counts, a fault counts toward one, a pass
        toward a clear. Answers the open breach on that clause, if any, and whether the delivery was
        returned to the queue."""
        return breaches.report(binding, body.clause, body.verdict, body.evidence, body.delivery_id)

    @app.post("/api/adapter/unbound")
    def adapter_unbound(body: UnboundIn, request: Request) -> dict[str, Any]:
        """An adapter that cannot bind reports a probe breach: it opens or counts one, at most once a
        minute per (provider, version, clause). Answers the open breach and whether this report counted."""
        require_enrollment(request)
        return breaches.unbound(
            body.provider, body.runtime_version, body.adapter_version, body.clause, body.evidence
        )

    @app.post("/api/adapter/recover")
    def adapter_recover(body: RecoverIn, request: Request) -> dict[str, Any]:
        """An adapter whose registration was refused for want of the current token asks the owner to release
        the session. It changes no binding; the answer says whether the owner was told now."""
        require_enrollment(request)
        hub: Hub | None = getattr(request.app.state, "hub", None)

        def live(binding_id: str) -> bool:
            polled = polled_at.get(binding_id)
            watched = hub is not None and hub.watching(binding_id)
            return watched or (polled is not None and time.time() - polled < waker.LIVE_SECONDS)

        return {
            **store.request_recovery(body.provider, body.native_id, live),
            "owner_name": settings.owner_name,
        }

    @app.get("/api/adapter/notices")
    def adapter_notices(binding: Adapter) -> dict[str, Any]:
        """Each sender that posts status notices to this session, with its counts; nothing is marked read."""
        senders = store.notice_senders(binding.id)
        for sender in senders:
            sender["conversation_id"] = _reply_id(sender["conversation_id"])
        return {"senders": senders}

    @app.get("/api/adapter/notices/{sender}")
    def adapter_notices_from(
        sender: str, binding: Adapter, after: int | None = None, limit: int = 50
    ) -> dict[str, Any]:
        """One sender's notices to this session, oldest first, after `after` or else after what it has read;
        what is returned is marked read."""
        page = store.read_notices(binding.id, sender, after, limit)
        page["conversation_id"] = _reply_id(page["conversation_id"])
        for notice in page["notices"]:
            notice["id"] = _reply_id(notice["id"])
        return page

    @app.post("/api/adapter/heartbeat", status_code=204)
    def heartbeat(binding: Adapter) -> None:
        store.heartbeat(binding.id)

    @app.post("/api/adapter/title")
    def retitle(body: TitleIn, binding: Adapter) -> dict[str, Any]:
        """The session was renamed in its runtime: its binding takes the new title without registering
        again, so nothing it holds is reset. `shared_with` lists the other active sessions with the same
        title without case: a recipient name in a conversation they share is refused as ambiguous, while a
        task's `to` (the exact title, live sessions only) stays unique unless a live one has it exactly."""
        renamed, shared = store.retitle_binding(binding, body.title)
        return {
            "binding": _public_binding(
                renamed, store.highest_adapter_version(), expired=store.binding_expired(renamed)
            ),
            "shared_with": shared,
        }

    @app.post("/api/adapter/turn")
    def turn(body: TurnIn, binding: Adapter) -> dict[str, Any]:
        """The session's turn state, sent on each change and again after registration. A queue-mode message
        waits in the claim while it is busy or waiting."""
        kept, applied = tasks.report_turn(store, binding, body.state, body.waiting_for, body.seq)
        return {"state": kept.turn_state, "waiting_for": kept.turn_waiting_for, "applied": applied}

    @app.post("/api/adapter/claim")
    def claim(binding: Adapter, response: Response, body: ClaimIn | None = None) -> dict[str, Any] | None:
        if binding.on_demand != (body is not None and body.pull):
            raise Invalid("on_demand claim requires pull; a wake binding cannot pull")
        polled_at[binding.id] = time.time()
        store.note_binding_contact(binding)
        if body is not None and body.turn is not None:
            # Before the queue hold is judged: the reading sent now beats whatever was reported last.
            tasks.report_turn(store, binding, body.turn.state, body.turn.waiting_for, body.turn.seq)
        if body is not None and body.notice is not None:
            store.set_notice(binding.id, binding.lease_generation, body.notice.pending)
        rewake = take_rewake(store, binding.id, binding.lease_generation)
        if rewake is not None:
            # A due re-wake for the delivery already in flight: the adapter repeats its fixed wake line.
            due, message, kind = rewake
            return {
                "rewake": {
                    "delivery_id": due.id,
                    "message_id": message.id,
                    "conversation_id": message.conversation_id,
                    "conversation_kind": kind,
                    "attempt": due.rewakes,
                    "limit": policy.rewake_limit,
                }
            }
        claimed = store.claim_next(binding.id, binding.lease_generation)
        if claimed is None:
            response.status_code = 204
            return None
        delivery, message = claimed
        message_body = {**asdict(message), **shown_envelope(store.envelope(message))}
        message_body["id"] = _reply_id(message.id)
        message_body["conversation_id"] = _reply_id(message.conversation_id)
        if message.parent_id is not None:
            message_body["parent_id"] = _reply_id(message.parent_id)
        conversation = _detail(Actor.binding(binding.id), message.conversation_id)
        conversation["id"] = _reply_id(message.conversation_id)
        return {"delivery": asdict(delivery), "message": message_body, "conversation": conversation}

    @app.get("/api/adapter/deliveries")
    def own_deliveries(
        binding: Adapter, state: Annotated[str, Query(min_length=1, max_length=200)]
    ) -> list[dict[str, Any]]:
        """The calling session's own deliveries in the given states (comma separated), for an adapter that
        restarted or lost the broker to reconcile against. Reads only: no claim, no liveness."""
        found = store.deliveries_in_states(binding.id, [s.strip() for s in state.split(",")])
        return [
            {
                **d,
                "message_id": _reply_id(d["message_id"]),
                "conversation_id": _reply_id(d["conversation_id"]),
            }
            for d in found
        ]

    @app.post("/api/adapter/deliveries/{delivery_id}/state")
    def delivery_state(delivery_id: str, body: StateIn, binding: Adapter) -> dict[str, Any]:
        return asdict(
            store.transition(
                delivery_id,
                binding.id,
                binding.lease_generation,
                body.state,
                body.native_turn_id,
                body.reason,
            )
        )

    @app.post("/api/adapter/deliveries/{delivery_id}/wake", status_code=204)
    def delivery_wake(delivery_id: str, body: WakeIn, binding: Adapter) -> None:
        record_wake(
            store, delivery_id, binding.id, binding.lease_generation, body.attempt, body.ok, body.error
        )

    @app.post("/api/adapter/deliveries/{delivery_id}/extend")
    def delivery_extend(delivery_id: str, binding: Adapter) -> dict[str, Any]:
        """A turn still working on the request this delivery carries moves that request's answer deadline
        on; nothing else moves it."""
        answer_by = store.extend_request(delivery_id, binding.id, binding.lease_generation)
        return {"delivery_id": delivery_id, "answer_by": utc_iso(answer_by)}

    @app.post("/api/adapter/deliveries/{delivery_id}/taken")
    def delivery_taken(delivery_id: str, binding: Adapter) -> dict[str, Any]:
        """A turn took the notice this delivery waits behind: the session is reading it now, so the
        delivery is queued no longer. Said once per delivery; saying it again changes nothing."""
        return {"recorded": record_taken(store, delivery_id, binding.id, binding.lease_generation)}

    @app.post("/api/adapter/deliveries/{delivery_id}/late-read")
    def delivery_late_read(delivery_id: str, binding: Adapter) -> dict[str, Any]:
        pointer = late_read(store, delivery_id, binding.id, binding.lease_generation)
        for key in ("conversation_id", "message_id"):
            if isinstance(pointer.get(key), str):
                pointer[key] = _reply_id(pointer[key])
        return pointer

    @app.post("/api/adapter/messages")
    def adapter_message(
        body: AdapterMessageIn, binding: Adapter, request: Request, response: Response
    ) -> dict[str, Any]:
        result = store.post_message(
            Actor.binding(binding.id),
            _stored_id(body.conversation_id),
            body.client_message_id,
            body.text,
            body.recipients,
            _stored_id(body.parent_id) if body.parent_id is not None else None,
            body.mode,
        )
        response.status_code = 201 if result.created else 200
        posted = asdict(result)
        posted["message"].update(store.envelope(result.message))
        posted["message"]["id"] = _reply_id(result.message.id)
        posted["recipients_seen"] = [
            {
                "binding_id": d.binding_id,
                "title": store.get_binding(d.binding_id).title,
                **seen(d.binding_id, request.app.state.hub),
            }
            for d in result.deliveries
        ]
        # An empty recipients_seen reads like a delivery that failed: say who the post reached.
        if result.owner_only:
            posted["reaches"] = OWNER_ONLY.format(owner=settings.owner_name)
        posted["broker_started_at"] = started_at
        return posted

    @app.post("/api/adapter/tasks", status_code=201)
    def adapter_task_create(body: TaskIn, binding: Adapter) -> dict[str, Any]:
        return tasks.create_task(
            store, binding, body.to, body.task, body.done_when, body.parent_task_id, body.mode
        )

    @app.post("/api/adapter/tasks/keyed", status_code=201)
    def adapter_task_create_keyed(body: KeyedTaskIn, binding: Adapter, response: Response) -> dict[str, Any]:
        task, created = tasks.post_task(
            store,
            binding,
            body.to,
            body.task,
            body.done_when,
            body.parent_task_id,
            body.mode,
            body.idempotency_key,
        )
        if not created:
            response.status_code = 200
        return task

    @app.get("/api/adapter/tasks")
    def adapter_tasks(
        binding: Adapter,
        role: Literal["requester", "assignee", "both"] = "both",
        open_only: Annotated[int, Query(alias="open", ge=0, le=1)] = 1,
    ) -> list[dict[str, Any]]:
        """The session's own tasks. open=1 keeps live ones and finished ones whose result is unread;
        open=0 lists every task."""
        return tasks.list_tasks(store, binding, role, bool(open_only))

    @app.get("/api/adapter/tasks/{task_id}")
    def adapter_task(task_id: str, binding: Adapter) -> dict[str, Any]:
        return tasks.get_task(store, binding, task_id)

    @app.post("/api/adapter/tasks/{task_id}/cancel")
    def adapter_task_cancel(task_id: str, binding: Adapter, body: CancelIn | None = None) -> dict[str, Any]:
        return tasks.cancel(store, Actor.binding(binding.id), task_id, body.reason if body else None)

    @app.post("/api/adapter/tasks/{task_id}/report")
    def adapter_task_report(task_id: str, body: ReportIn, binding: Adapter) -> dict[str, Any]:
        return tasks.report(store, binding, task_id, body.outcome, body.result)

    @app.post("/api/adapter/tasks/{task_id}/questions", status_code=201)
    def adapter_task_ask(task_id: str, body: QuestionIn, binding: Adapter) -> dict[str, Any]:
        return tasks.ask(store, binding, task_id, body.question)

    @app.post("/api/adapter/questions/{question_id}/answer")
    def adapter_question_answer(question_id: str, body: AnswerIn, binding: Adapter) -> dict[str, Any]:
        return tasks.answer(store, binding, question_id, body.answer)

    @app.post("/api/adapter/questions/{question_id}/withdraw")
    def adapter_question_withdraw(question_id: str, binding: Adapter) -> dict[str, Any]:
        return tasks.withdraw(store, binding, question_id)

    @app.post("/api/adapter/spawns", status_code=201)
    def adapter_spawn(body: SpawnIn, binding: Adapter) -> dict[str, Any]:
        """A session asks a host's waker for a worker; the task comes back to it as a delegated task."""
        return spawns.create(
            store,
            Actor.binding(binding.id),
            **body.model_dump(),
            requires_owner=settings.spawn_requires_owner,
        )

    @app.get("/api/adapter/spawns")
    def adapter_spawns(
        binding: Adapter, open_only: Annotated[int, Query(alias="open", ge=0, le=1)] = 0
    ) -> list[dict[str, Any]]:
        return spawns.list_for(store, Actor.binding(binding.id), bool(open_only))

    @app.get("/api/adapter/spawns/{spawn_id}")
    def adapter_spawn_get(spawn_id: str, binding: Adapter) -> dict[str, Any]:
        return spawns.get(store, Actor.binding(binding.id), spawn_id)

    @app.post("/api/adapter/spawns/{spawn_id}/release")
    def adapter_spawn_release(
        spawn_id: str, binding: Adapter, body: CancelIn | None = None
    ) -> dict[str, Any]:
        return spawns.release(store, Actor.binding(binding.id), spawn_id, body.reason if body else None)

    @app.post("/api/adapter/limits", status_code=201)
    def adapter_limit(body: LimitIn, binding: Adapter, response: Response) -> dict[str, Any]:
        """A usage-limit failure and when it resets; a repeat of the same run and reset answers the row."""
        row, created = resume.record_limit(
            store, binding, body.run_id, body.source, body.matched, body.failed_at, body.reset_at
        )
        response.status_code = 201 if created else 200
        return row

    @app.post("/api/adapter/limits/{resume_id}/skip")
    def adapter_limit_skip(resume_id: str, body: SkipIn, binding: Adapter) -> dict[str, Any]:
        return resume.skip(store, binding, resume_id, body.reason)

    @app.post("/api/adapter/receipts")
    def adapter_receipts(binding: Adapter) -> list[dict[str, Any]]:
        """Read receipts for this session's messages since its last call, each reported once. Nothing
        wakes a session for them: the adapter asks when the session reads its messages."""
        return [
            {
                "message_id": _reply_id(r.message_id),
                "conversation_id": _reply_id(r.conversation_id),
                "recipient": r.recipient,
                "state": r.state,
                "read_at": utc_iso(r.read_at),
                "sent_at": utc_iso(r.sent_at),
            }
            for r in store.take_receipts(binding.id)
        ]

    @app.get("/api/adapter/conversations")
    def adapter_conversations(binding: Adapter) -> list[dict[str, Any]]:
        conversations = store.conversations_for(Actor.binding(binding.id))
        return [{**asdict(c), "id": _reply_id(c.id)} for c in conversations]

    @app.get("/api/adapter/conversations/{conversation_id}")
    def adapter_conversation(conversation_id: str, binding: Adapter) -> dict[str, Any]:
        internal_id = _stored_id(conversation_id)
        detail = _detail(Actor.binding(binding.id), internal_id)
        detail["id"] = _reply_id(internal_id)
        return detail

    @app.get("/api/adapter/messages/{message_id}")
    def adapter_message_record(message_id: str, binding: Adapter, request: Request) -> dict[str, Any]:
        record = store.message_record(Actor.binding(binding.id), _stored_id(message_id))
        store.note_binding_activity(binding)
        body = asdict(record)
        body["message"].update(shown_envelope(store.envelope(record.message)))
        body["message"]["id"] = _reply_id(record.message.id)
        body["message"]["conversation_id"] = _reply_id(record.message.conversation_id)
        if record.message.parent_id is not None:
            body["message"]["parent_id"] = _reply_id(record.message.parent_id)
        for event in body["events"]:
            event["conversation_id"] = _reply_id(event["conversation_id"])
            event["message_id"] = _reply_id(event["message_id"])
        for view in body["deliveries"]:
            view.update(seen(view["delivery"]["binding_id"], request.app.state.hub))
        body["broker_started_at"] = started_at
        return body

    @app.get("/api/adapter/conversations/{conversation_id}/events")
    def adapter_events(
        conversation_id: str, binding: Adapter, after: int = 0, limit: int = 100
    ) -> list[dict[str, Any]]:
        reader = Actor.binding(binding.id)
        events = [
            _public_event(e)
            for e in store.events_after(reader, _stored_id(conversation_id), after, min(limit, 500))
        ]
        if any(e["type"] == "message.accepted" for e in events):
            store.note_binding_activity(binding)
        for event in events:
            event["conversation_id"] = _reply_id(event["conversation_id"])
            if event["message_id"] is not None:
                event["message_id"] = _reply_id(event["message_id"])
        return events

    flows_api.mount(
        app,
        store,
        user=user,
        adapter=adapter,
        browser_csrf=_browser_csrf,
        device_bearer=_device_bearer,
        declared=declared,
        same=_same,
    )
    get = settings.supervisor
    if get is None and settings.model_assist_token:
        get = connect.supervisor(settings.model_assist_token)
    connect.mount(
        app,
        store,
        user=user,
        computer=connected_computer,
        network=connect.Network(get),
        releases=settings.releases_url.rstrip("/"),
        polled_at=polled_at.get,
        wake=lambda sessions: app.state.hub.wake(sessions),
    )
    app.state.readiness = readiness
    app.state.connector = connector
    app.state.runtime = breaches
    if connector is not None:
        _mount_connector(app, connector)
    return app


def _form(raw: bytes) -> dict[str, str]:
    return {k: v[0] for k, v in urllib.parse.parse_qs(raw.decode("utf-8", "replace")).items() if v}


def _mount_connector(app: FastAPI, connector: Connector) -> None:
    """The ChatGPT connector's routes: the only ones the public port serves (PublicOnly in __main__)."""
    no_store = {"Cache-Control": "no-store"}

    @app.get("/.well-known/oauth-protected-resource")
    @app.get("/.well-known/oauth-protected-resource/mcp")
    def protected_resource() -> dict[str, Any]:
        return connector.protected_resource()

    @app.get("/.well-known/oauth-authorization-server")
    def authorization_server() -> dict[str, Any]:
        return connector.authorization_server()

    @app.post("/oauth/register", status_code=201)
    async def register_client(request: Request) -> JSONResponse:
        try:
            body = await request.json()
            if not isinstance(body, dict):
                raise Invalid("a JSON object is required")
            return JSONResponse(await run_in_threadpool(connector.register_client, body), 201, no_store)
        except (BrokerError, ValueError) as exc:
            return JSONResponse({"error": "invalid_redirect_uri", "error_description": str(exc)}, 400)

    @app.get("/oauth/authorize", response_class=HTMLResponse)
    def authorize_form(request: Request) -> HTMLResponse:
        params = dict(request.query_params)
        refused = connector.check_authorize(params)
        if refused:
            # nosemgrep: raw-html-format -- the only interpolated value is html.escape'd
            return HTMLResponse(f"<p>{html.escape(refused)}</p>", 400)
        return HTMLResponse(connector.authorize_page(params), headers=no_store)

    @app.post("/oauth/authorize", response_model=None)
    async def authorize(request: Request) -> HTMLResponse | RedirectResponse:
        form = _form(await request.body())
        code = form.pop("pairing_code", "")
        client = request.client.host if request.client else ""
        try:
            target = await run_in_threadpool(connector.approve, form, code, client)
        except BrokerError as exc:
            status = 403 if isinstance(exc, Forbidden) else 400
            if connector.check_authorize(form):
                return HTMLResponse(f"<p>{html.escape(str(exc))}</p>", status)
            return HTMLResponse(connector.authorize_page(form, str(exc)), status, no_store)
        return RedirectResponse(target, 302, no_store)

    @app.post("/oauth/token")
    async def token(request: Request) -> JSONResponse:
        form = _form(await request.body())
        try:
            return JSONResponse(await run_in_threadpool(connector.token, form), 200, no_store)
        except BrokerError as exc:
            return JSONResponse({"error": str(exc)}, 400, no_store)

    @app.post("/mcp", response_model=None)
    async def mcp(request: Request) -> JSONResponse | Response:
        origin = request.headers.get("origin")
        if foreign_origin(origin, connector.allowed_origins):
            return JSONResponse({"error": f"origin {origin!r} is not allowed"}, 403)
        try:
            await run_in_threadpool(connector.authenticate, request.headers.get("authorization", ""))
        except Unauthorized as exc:
            return JSONResponse(
                {"error": "invalid_token", "error_description": str(exc)},
                401,
                {"WWW-Authenticate": connector.challenge_header() + ', error="invalid_token"'},
            )
        try:
            message = await request.json()
        except ValueError:
            return JSONResponse(
                {"jsonrpc": "2.0", "id": None, "error": {"code": -32700, "message": "parse error"}}
            )
        if not isinstance(message, dict):
            return JSONResponse(
                {"jsonrpc": "2.0", "id": None, "error": {"code": -32600, "message": "one request per POST"}}
            )
        admission = admit(request.headers, message)
        if admission.refused:
            refusal = await run_in_threadpool(connector.refuse, message, admission)
            return JSONResponse(refusal, admission.status)
        answer = await run_in_threadpool(connector.rpc, message, admission.modern)
        if answer is None:
            return Response(status_code=202)
        return JSONResponse(answer[1], answer[0])

    @app.get("/mcp")
    def mcp_stream() -> Response:
        return Response(status_code=405, headers={"Allow": "POST"})
