"""Catálogo de modelos disponibles en los proveedores de IA."""

from __future__ import annotations

from typing import Annotated, Literal

from fastapi import APIRouter, Depends, Request, status
from pydantic import BaseModel, ConfigDict, Field

from app.core.deps import (
    AuthDep,
    StateDep,
    client_ip,
    require_local_profile,
    require_permission,
)
from app.core.errors import AppError
from app.llm.base import ModelInfo
from app.modules.auth.context import AuthContext
from app.modules.models_catalog.pulls import PullState
from app.security.rbac import Permission

router = APIRouter(prefix="/models", tags=["models"])


class ModelOut(BaseModel):
    provider: str
    name: str
    size_bytes: int | None
    family: str | None
    parameter_size: str | None
    quantization: str | None
    context_length: int | None
    capabilities: list[str]
    is_default: bool


def _to_out(info: ModelInfo, default_model: str) -> ModelOut:
    return ModelOut(
        provider=info.provider,
        name=info.name,
        size_bytes=info.size_bytes,
        family=info.family,
        parameter_size=info.parameter_size,
        quantization=info.quantization,
        context_length=info.context_length,
        capabilities=list(info.capabilities),
        is_default=info.name == default_model,
    )


@router.get("", response_model=list[ModelOut])
async def list_models(state: StateDep, _auth: AuthDep) -> list[ModelOut]:
    """Modelos instalados. Devuelve 503 si el motor de IA no está disponible."""
    models = await state.llm.get().list_models()
    default = state.settings.default_model
    return sorted((_to_out(m, default) for m in models), key=lambda m: (not m.is_default, m.name))


# ------------------------------------------------------------------ descarga de modelos
PullerDep = Annotated[AuthContext, Depends(require_permission(Permission.MODELS_PULL))]
LocalOnly = [Depends(require_local_profile)]
#: Solo el registro oficial de Ollama: ``modelo[:etiqueta]`` o ``usuario/modelo[:etiqueta]``.
#: Sin puntos en el usuario: ``otro-servidor.com/x`` apuntaría a un registro ajeno.
MODEL_NAME = (
    r"^([a-z0-9][a-z0-9_-]{0,63}/)?[a-z0-9][a-z0-9._-]{0,63}(:[A-Za-z0-9][A-Za-z0-9._-]{0,63})?$"
)


class RequiredModelOut(BaseModel):
    name: str
    purpose: Literal["chat", "embeddings"]
    installed: bool


class ModelSetupOut(BaseModel):
    engine_ok: bool
    engine_version: str | None
    models: list[RequiredModelOut]


class PullRequest(BaseModel):
    model_config = ConfigDict(extra="forbid")

    model: Annotated[str, Field(pattern=MODEL_NAME)]


class PullOut(BaseModel):
    model_config = ConfigDict(from_attributes=True)

    model: str
    status: Literal["running", "done", "error", "cancelled"]
    detail: str
    completed_bytes: int
    total_bytes: int


class PullStatusOut(BaseModel):
    pull: PullOut | None


def _pull_out(pull: PullState | None) -> PullStatusOut:
    return PullStatusOut(pull=PullOut.model_validate(pull) if pull else None)


def _same_model(a: str, b: str) -> bool:
    """``nomic-embed-text`` y ``nomic-embed-text:latest`` son el mismo modelo."""
    return (a if ":" in a else f"{a}:latest") == (b if ":" in b else f"{b}:latest")


@router.get("/setup", response_model=ModelSetupOut)
async def model_setup(state: StateDep, _auth: AuthDep) -> ModelSetupOut:
    """Estado del primer arranque: ¿está el motor de IA y los modelos que usa MILT?"""
    provider = state.llm.get()
    health = await provider.health()
    engine_ok = health.ok
    installed: list[str] = []
    if engine_ok:
        try:
            installed = [m.name for m in await provider.list_models()]
        except AppError:
            engine_ok = False
    settings = state.settings
    wanted: list[tuple[str, Literal["chat", "embeddings"]]] = [
        (settings.default_model, "chat"),
        (settings.embedding_model, "embeddings"),
    ]
    return ModelSetupOut(
        engine_ok=engine_ok,
        engine_version=health.version,
        models=[
            RequiredModelOut(
                name=name,
                purpose=purpose,
                installed=any(_same_model(name, other) for other in installed),
            )
            for name, purpose in wanted
        ],
    )


@router.get("/pull", response_model=PullStatusOut, dependencies=LocalOnly)
async def pull_status(state: StateDep, _auth: PullerDep) -> PullStatusOut:
    return _pull_out(state.pulls.state)


@router.post(
    "/pull",
    response_model=PullStatusOut,
    status_code=status.HTTP_202_ACCEPTED,
    dependencies=LocalOnly,
)
async def start_pull(
    body: PullRequest, request: Request, state: StateDep, auth: PullerDep
) -> PullStatusOut:
    """Descarga un modelo del registro oficial (solo administradores y en local)."""
    pull = state.pulls.start(state.llm.get(), body.model)
    await state.audit.record(
        "models.pull",
        user_id=auth.user.id,
        target_type="model",
        target_id=body.model,
        ip=client_ip(request),
    )
    return _pull_out(pull)


@router.delete("/pull", response_model=PullStatusOut, dependencies=LocalOnly)
async def cancel_pull(state: StateDep, _auth: PullerDep) -> PullStatusOut:
    await state.pulls.cancel()
    return _pull_out(state.pulls.state)


@router.get("/{name:path}", response_model=ModelOut)
async def get_model(name: str, state: StateDep, _auth: AuthDep) -> ModelOut:
    info = await state.llm.get().get_model(name)
    return _to_out(info, state.settings.default_model)
