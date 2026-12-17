"""Client SDK for the duplex-chat broker.

AgentClient joins as a session, ServiceClient is a named service, OwnerClient is the owner's device.
"""

from .agent import AgentClient, Inbound, Registration, SendResult
from .errors import (
    BadRequestError,
    ConflictError,
    DuplexError,
    ForbiddenError,
    GoneError,
    InvalidError,
    NotFoundError,
    RateLimitedError,
    ServerError,
    TransportError,
    UnauthenticatedError,
)
from .live import LiveEvents
from .owner import OwnerClient
from .service import RequestRecord, ServiceClient

__version__ = "0.1.0"

__all__ = [
    "AgentClient",
    "BadRequestError",
    "ConflictError",
    "DuplexError",
    "ForbiddenError",
    "GoneError",
    "Inbound",
    "InvalidError",
    "LiveEvents",
    "NotFoundError",
    "OwnerClient",
    "RateLimitedError",
    "Registration",
    "RequestRecord",
    "SendResult",
    "ServerError",
    "ServiceClient",
    "TransportError",
    "UnauthenticatedError",
    "__version__",
]
