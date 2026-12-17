"""Provider identity shared by enrollment, recovery and durable binding storage.

Enrollment permits a provider name, not capabilities: each genuine native adapter still declares
only the message modes and lifecycle operations its measured runtime supports.
"""

from typing import Literal, get_args

SessionProvider = Literal[
    "claude", "codex", "opencode", "antigravity", "grok", "gemini", "cursor", "pi", "devin"
]
RegistrationProvider = Literal[SessionProvider, "mock"]
Provider = Literal[RegistrationProvider, "model", "broker", "chatgpt"]

ADAPTER_PROVIDERS: tuple[str, ...] = get_args(SessionProvider)
# The providers whose sessions read on demand: they register with `capabilities.delivery: "on_demand"`, have
# no re-wake route, and read their mail when their own tool next asks for it.
PULL_PROVIDERS: frozenset[str] = frozenset({"antigravity", "grok", "gemini", "cursor", "pi", "devin"})
PROVIDER_SQL = "(" + ", ".join(repr(name) for name in get_args(Provider)) + ")"
