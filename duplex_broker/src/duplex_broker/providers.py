"""Provider identity shared by enrollment, recovery and durable binding storage.

Enrollment permits a provider name, not capabilities: each genuine native adapter still declares
only the message modes and lifecycle operations its measured runtime supports.
"""

from typing import Literal, get_args

SessionProvider = Literal["claude", "codex", "opencode", "antigravity"]
RegistrationProvider = Literal[SessionProvider, "mock"]
Provider = Literal[RegistrationProvider, "model", "broker", "chatgpt"]

ADAPTER_PROVIDERS: tuple[str, ...] = get_args(SessionProvider)
PROVIDER_SQL = "(" + ", ".join(repr(name) for name in get_args(Provider)) + ")"
