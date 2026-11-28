"""Descarga de modelos en el motor local, de una en una y con progreso consultable."""

from __future__ import annotations

import asyncio
import contextlib
from dataclasses import dataclass, replace
from typing import Literal

import structlog

from app.core.errors import AppError, ConflictError, ServiceUnavailableError
from app.llm.base import LLMProvider, SupportsPull

log = structlog.get_logger(__name__)

PullStatus = Literal["running", "done", "error", "cancelled"]


@dataclass(frozen=True)
class PullState:
    model: str
    status: PullStatus = "running"
    detail: str = "Preparando la descarga…"
    completed_bytes: int = 0
    total_bytes: int = 0


class PullManager:
    def __init__(self) -> None:
        self._state: PullState | None = None
        self._task: asyncio.Task[None] | None = None

    @property
    def state(self) -> PullState | None:
        return self._state

    @property
    def running(self) -> bool:
        return self._task is not None and not self._task.done()

    def start(self, provider: LLMProvider, model: str) -> PullState:
        if not isinstance(provider, SupportsPull):
            raise ServiceUnavailableError(
                "El motor de IA configurado no permite descargar modelos."
            )
        if self.running:
            raise ConflictError("Ya hay una descarga en curso. Espera a que termine o cancélala.")
        self._state = PullState(model=model)
        self._task = asyncio.create_task(self._run(provider, model))
        return self._state

    async def _run(self, provider: SupportsPull, model: str) -> None:
        layers: dict[str, tuple[int, int]] = {}
        try:
            async for progress in provider.pull(model):
                if progress.digest and progress.total:
                    layers[progress.digest] = (progress.completed or 0, progress.total)
                self._update(
                    detail=progress.status,
                    completed_bytes=sum(done for done, _total in layers.values()),
                    total_bytes=sum(total for _done, total in layers.values()),
                )
            self._update(status="done", detail="Modelo instalado.")
        except asyncio.CancelledError:
            self._update(status="cancelled", detail="Descarga cancelada.")
            raise
        except AppError as exc:
            self._update(status="error", detail=exc.detail or exc.title)
        except Exception:
            log.exception("model_pull_failed", model=model)
            self._update(status="error", detail="Error inesperado durante la descarga.")

    def _update(
        self,
        *,
        detail: str,
        status: PullStatus = "running",
        completed_bytes: int | None = None,
        total_bytes: int | None = None,
    ) -> None:
        if self._state is None:
            return
        self._state = replace(
            self._state,
            status=status,
            detail=detail,
            completed_bytes=self._state.completed_bytes
            if completed_bytes is None
            else completed_bytes,
            total_bytes=self._state.total_bytes if total_bytes is None else total_bytes,
        )

    async def cancel(self) -> None:
        """Cancela la descarga (Ollama conserva lo ya bajado y la puede reanudar)."""
        task = self._task
        if task is None or task.done():
            return
        task.cancel()
        with contextlib.suppress(asyncio.CancelledError):
            await task
        # Si se canceló antes de que la tarea empezara a ejecutarse, no llegó a anotarlo.
        if self._state is not None and self._state.status == "running":
            self._update(status="cancelled", detail="Descarga cancelada.")
