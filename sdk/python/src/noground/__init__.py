"""noground: fast, low-cost computer use for any model, in any sandbox.

The model writes short action lines instead of tool calls, and each line runs the moment it is complete, inside the
sandbox, next to the screen. See https://github.com/tcmartin/noground
"""

__version__ = "0.7.0"

from .computer import Computer, Result  # noqa: E402
from .models import Anthropic, Model, ModelError, OpenAI, Usage  # noqa: E402
from .sandboxes import E2B, Docker, Local, Sandbox  # noqa: E402

__all__ = ["Computer", "Result", "OpenAI", "Anthropic", "Model", "ModelError", "Usage", "Sandbox", "Local", "Docker", "E2B", "run"]


def run(task: str, sandbox: Sandbox, model: Model, *, timeout: float | None = None, **options) -> Result:
    """Runs one task and returns how it ended. For several tasks in a row, use Computer."""
    import asyncio

    async def go() -> Result:
        async with Computer(sandbox, model, **options) as pc:
            return await pc.run(task, timeout=timeout)

    return asyncio.run(go())
