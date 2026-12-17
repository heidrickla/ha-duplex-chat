"""The flow routes (flows.py): the owner's, a session's, and a flow runner's.

Who may do what is decided here, before the store is asked:
- a session (its adapter token) proposes a definition, starts an approved flow and reads its own runs;
- the owner reads, starts, cancels, issues and revokes runner tokens, rejects and revokes definitions;
- only the owner's browser, or an owner device the owner allowed from a browser, approves a definition or
  decides a gate. Any other bearer token (a session's, a service's, a runner's) is refused there, and so is
  an owner device token on a call that declares an agent session as its client;
- a runner (its runner token) claims the checks for its own host and reports them.
"""

# No `from __future__ import annotations`: FastAPI resolves the dependency aliases from the annotations.

from collections.abc import Callable, Mapping
from typing import Annotated, Any, Literal

from fastapi import Depends, FastAPI, Query, Request, Response
from pydantic import BaseModel, ConfigDict, Field

from . import flowdef, flows
from .store import DEVICE_TOKEN_PREFIX, Actor, Binding, Declared, Device, Forbidden, Store

# What an agent session's adapter declares as its client (Estate-Client).
AGENT_CLIENTS = frozenset({"claude", "codex", "opencode", "antigravity"})


class DefinitionIn(BaseModel):
    model_config = ConfigDict(extra="forbid")
    source: str = Field(min_length=1, max_length=flowdef.MAX_SOURCE)


class StartIn(BaseModel):
    model_config = ConfigDict(extra="forbid")
    name: str = Field(min_length=1, max_length=64)
    inputs: dict[str, str] = Field(default_factory=dict, max_length=flowdef.MAX_INPUTS)


class ApproveIn(BaseModel):
    model_config = ConfigDict(extra="forbid")
    digest: str = Field(min_length=64, max_length=80)
    note: str | None = Field(default=None, max_length=1000)


class NoteIn(BaseModel):
    model_config = ConfigDict(extra="forbid")
    note: str | None = Field(default=None, max_length=1000)


class GateIn(BaseModel):
    model_config = ConfigDict(extra="forbid")
    decision: Literal["approve", "reject"]
    note: str | None = Field(default=None, max_length=1000)


class RunnerIn(BaseModel):
    model_config = ConfigDict(extra="forbid")
    host: str = Field(min_length=1, max_length=63)


class GateDeviceIn(BaseModel):
    model_config = ConfigDict(extra="forbid")
    decides_gates: bool


class CheckResultIn(BaseModel):
    model_config = ConfigDict(extra="forbid")
    exit_code: int | None
    output: str = Field(default="", max_length=256 * 1024)
    timed_out: bool = False


class CheckRefuseIn(BaseModel):
    model_config = ConfigDict(extra="forbid")
    reason: str = Field(min_length=1, max_length=2000)


def mount(
    app: FastAPI,
    store: Store,
    *,
    user: Callable[[Request], Actor],
    adapter: Callable[[Request], Binding],
    browser_csrf: Callable[[dict[str, str], str | None], str],
    device_bearer: Callable[[Mapping[str, str]], Device | None],
    declared: Callable[[Mapping[str, str]], Declared | None],
    same: Callable[[str, str], bool],
) -> None:
    def browser(request: Request) -> Actor:
        """The owner's browser alone: no bearer token of any kind, and the CSRF token on a write."""
        if request.headers.get("authorization"):
            raise Forbidden("only the owner's browser does this")
        csrf = browser_csrf(dict(request.cookies), request.client.host if request.client else None)
        if request.method != "GET" and not same(request.headers.get("x-csrf-token", ""), csrf):
            raise Forbidden("missing or wrong CSRF token")
        return Actor.user(store.owner)

    def decider(request: Request) -> str:
        """Who decides a gate or approves a definition: the owner's browser, or an owner device the owner
        allowed. A session's token is refused, and so is a device token a session is using."""
        header = request.headers.get("authorization", "")
        if not header:
            browser(request)
            return f"{store.owner} (browser)"
        token = header.removeprefix("Bearer ") if header.startswith("Bearer ") else ""
        if not token.startswith(DEVICE_TOKEN_PREFIX):
            raise Forbidden(
                "a session's or service's token cannot decide a gate or approve a flow: only the owner does"
            )
        found = device_bearer(request.headers)
        if found is None:
            raise Forbidden("a session's or service's token cannot decide a gate or approve a flow")
        said = declared(request.headers)
        if said is not None and said.client in AGENT_CLIENTS:
            raise Forbidden(
                f"a {said.client} session cannot decide a gate, even through an owner device token"
            )
        if not flows.device_decides(store, found.id):
            raise Forbidden(
                f"the device {found.label} may not decide gates; allow it from the panel's Flows view"
            )
        return f"{store.owner} (device {found.label})"

    def runner(request: Request) -> dict[str, Any]:
        header = request.headers.get("authorization", "")
        token = header.removeprefix("Bearer ") if header.startswith("Bearer ") else ""
        if not token.startswith(flows.RUNNER_TOKEN_PREFIX):
            raise Forbidden("flow runner token required")
        return flows.authenticate_runner(store, token)

    User = Annotated[Actor, Depends(user)]
    Session = Annotated[Binding, Depends(adapter)]
    Browser = Annotated[Actor, Depends(browser)]
    Decider = Annotated[str, Depends(decider)]
    Runner = Annotated[dict[str, Any], Depends(runner)]

    # The owner

    @app.get("/api/flows/definitions")
    def owner_definitions(actor: User) -> list[dict[str, Any]]:
        return flows.definitions(store)

    @app.post("/api/flows/definitions", status_code=201)
    def owner_propose(body: DefinitionIn, actor: User, response: Response) -> dict[str, Any]:
        view, created = flows.propose(store, actor, body.source)
        response.status_code = 201 if created else 200
        return view

    @app.get("/api/flows/definitions/{definition_id}")
    def owner_definition(definition_id: str, actor: User) -> dict[str, Any]:
        return flows.definition(store, definition_id)

    @app.post("/api/flows/definitions/{definition_id}/approve")
    def owner_approve(definition_id: str, body: ApproveIn, who: Decider) -> dict[str, Any]:
        return flows.approve(store, who, definition_id, body.digest, body.note)

    @app.post("/api/flows/definitions/{definition_id}/reject")
    def owner_reject(definition_id: str, actor: User, body: NoteIn | None = None) -> dict[str, Any]:
        return flows.reject(store, store.owner, definition_id, body.note if body else None)

    @app.post("/api/flows/definitions/{definition_id}/revoke")
    def owner_revoke(definition_id: str, actor: User, body: NoteIn | None = None) -> dict[str, Any]:
        return flows.revoke(store, store.owner, definition_id, body.note if body else None)

    @app.post("/api/flows/start", status_code=201)
    def owner_start(body: StartIn, actor: User) -> dict[str, Any]:
        return flows.start(store, actor, body.name, body.inputs)

    @app.get("/api/flows/runs")
    def owner_runs(
        actor: User, open_only: Annotated[int, Query(alias="open", ge=0, le=1)] = 0
    ) -> list[dict[str, Any]]:
        return flows.owner_runs(store, bool(open_only))

    @app.get("/api/flows/runs/{run_id}")
    def owner_run(run_id: str, actor: User) -> dict[str, Any]:
        return flows.owner_run(store, run_id)

    @app.post("/api/flows/runs/{run_id}/cancel")
    def owner_cancel(run_id: str, actor: User, body: NoteIn | None = None) -> dict[str, Any]:
        return flows.cancel(store, actor, run_id, body.note if body else None)

    @app.post("/api/flows/runs/{run_id}/gates/{step_id}")
    def owner_gate(run_id: str, step_id: str, body: GateIn, who: Decider) -> dict[str, Any]:
        return flows.decide_gate(store, who, run_id, step_id, body.decision, body.note)

    @app.get("/api/flows/runners")
    def owner_runners(actor: User) -> list[dict[str, Any]]:
        return flows.runners(store)

    @app.post("/api/flows/runners", status_code=201)
    def owner_issue_runner(body: RunnerIn, actor: User) -> dict[str, Any]:
        view, token = flows.issue_runner(store, body.host)
        return {"runner": view, "token": token}

    @app.post("/api/flows/runners/{runner_id}/revoke")
    def owner_revoke_runner(runner_id: str, actor: User) -> dict[str, Any]:
        return flows.revoke_runner(store, runner_id)

    @app.get("/api/flows/gate-devices")
    def owner_gate_devices(actor: User) -> list[dict[str, Any]]:
        return flows.gate_devices(store)

    @app.post("/api/flows/gate-devices/{device_id}")
    def owner_gate_device(device_id: str, body: GateDeviceIn, actor: Browser) -> dict[str, Any]:
        return flows.set_gate_device(store, device_id, body.decides_gates)

    # A session

    @app.post("/api/adapter/flows/definitions", status_code=201)
    def session_propose(body: DefinitionIn, binding: Session, response: Response) -> dict[str, Any]:
        view, created = flows.propose(store, Actor.binding(binding.id), body.source)
        response.status_code = 201 if created else 200
        return view

    @app.post("/api/adapter/flows/start", status_code=201)
    def session_start(body: StartIn, binding: Session) -> dict[str, Any]:
        return flows.start(store, Actor.binding(binding.id), body.name, body.inputs)

    @app.get("/api/adapter/flows")
    def session_flows(binding: Session) -> dict[str, Any]:
        return flows.session_overview(store, binding)

    @app.get("/api/adapter/flows/runs/{run_id}")
    def session_run(run_id: str, binding: Session) -> dict[str, Any]:
        return flows.session_run(store, binding, run_id)

    # A runner

    @app.get("/api/flow-runner/whoami")
    def runner_whoami(found: Runner) -> dict[str, Any]:
        return {"runner_id": found["id"], "host": found["host"]}

    @app.post("/api/flow-runner/claim", response_model=None)
    def runner_claim(found: Runner) -> dict[str, Any] | Response:
        claimed = flows.claim(store, found)
        return Response(status_code=204) if claimed is None else claimed

    @app.post("/api/flow-runner/checks/{check_id}/result")
    def runner_result(check_id: str, body: CheckResultIn, found: Runner) -> dict[str, Any]:
        return flows.finish_check(store, found, check_id, body.exit_code, body.output, body.timed_out)

    @app.post("/api/flow-runner/checks/{check_id}/refuse")
    def runner_refuse(check_id: str, body: CheckRefuseIn, found: Runner) -> dict[str, Any]:
        return flows.refuse_check(store, found, check_id, body.reason)
