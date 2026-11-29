"""Primer arranque: estado del motor, descarga de modelos y sesión de escritorio."""

from __future__ import annotations

import asyncio
import time
from collections.abc import Callable
from typing import Any

import httpx
import pytest
from fastapi.testclient import TestClient
from pydantic import SecretStr

from app.llm.base import ProviderError
from app.llm.fake_provider import DEFAULT_FAKE_MODEL, FakeLLMProvider
from app.llm.ollama_provider import OllamaProvider
from tests.conftest import ADMIN_EMAIL, ADMIN_PASSWORD, API, auth_headers, login, register


def admin(client: TestClient) -> dict[str, str]:
    register(client, ADMIN_EMAIL, ADMIN_PASSWORD)
    return auth_headers(login(client, ADMIN_EMAIL, ADMIN_PASSWORD).json()["access_token"])


def wait_pull(client: TestClient, h: dict[str, str]) -> dict[str, Any]:
    for _ in range(100):
        pull: dict[str, Any] = client.get(f"{API}/models/pull", headers=h).json()["pull"]
        if pull["status"] != "running":
            return pull
        time.sleep(0.05)
    raise AssertionError("la descarga no terminó")


def test_setup_reports_missing_models_and_pull_installs_them(
    client_factory: Callable[..., TestClient],
) -> None:
    client = client_factory(provider=FakeLLMProvider())
    h = admin(client)
    assert client.get(f"{API}/models/pull", headers=h).json() == {"pull": None}
    setup = client.get(f"{API}/models/setup", headers=h).json()
    assert setup["engine_ok"] is True
    installed = {m["name"]: m["installed"] for m in setup["models"]}
    assert installed == {DEFAULT_FAKE_MODEL: True, "nomic-embed-text": False}

    started = client.post(f"{API}/models/pull", json={"model": "nomic-embed-text"}, headers=h)
    assert started.status_code == 202
    pull = wait_pull(client, h)
    assert pull["status"] == "done"
    assert pull["completed_bytes"] == pull["total_bytes"] == 100
    setup = client.get(f"{API}/models/setup", headers=h).json()
    assert all(m["installed"] for m in setup["models"])
    actions = [e["action"] for e in client.get(f"{API}/audit", headers=h).json()]
    assert "models.pull" in actions


def test_only_one_pull_and_cancel(client_factory: Callable[..., TestClient]) -> None:
    llm = FakeLLMProvider()
    llm.pull_delay = 30
    client = client_factory(provider=llm)
    h = admin(client)
    client.post(f"{API}/models/pull", json={"model": "a"}, headers=h)
    again = client.post(f"{API}/models/pull", json={"model": "b"}, headers=h)
    assert again.status_code == 409
    cancelled = client.delete(f"{API}/models/pull", headers=h).json()["pull"]
    assert cancelled["model"] == "a" and cancelled["status"] == "cancelled"


def test_pull_error_is_reported(client_factory: Callable[..., TestClient]) -> None:
    llm = FakeLLMProvider()
    llm.pull_fail_with = ProviderError("sin espacio en disco")
    client = client_factory(provider=llm)
    h = admin(client)
    client.post(f"{API}/models/pull", json={"model": "a"}, headers=h)
    pull = wait_pull(client, h)
    assert pull["status"] == "error" and "sin espacio" in pull["detail"]


@pytest.mark.parametrize(
    "name",
    [
        "hf.co/usuario/modelo",
        "malo.example/modelo",
        "http://malo.example/x",
        "../../etc/passwd",
        "modelo latest",
        "-modelo",
        "a" * 200,
        "modelo:eti queta",
        "modelo\n",
        "",
    ],
)
def test_pull_rejects_foreign_registries(client: TestClient, admin_token: str, name: str) -> None:
    response = client.post(
        f"{API}/models/pull", json={"model": name}, headers=auth_headers(admin_token)
    )
    assert response.status_code == 422


def test_pull_requires_admin(client: TestClient, user_token: str) -> None:
    h = auth_headers(user_token)
    assert client.post(f"{API}/models/pull", json={"model": "a"}, headers=h).status_code == 403
    assert client.get(f"{API}/models/pull", headers=h).status_code == 403
    assert client.delete(f"{API}/models/pull", headers=h).status_code == 403


@pytest.mark.parametrize(
    ("status", "body", "error"),
    [
        (
            200,
            '{"status":"pulling manifest"}\n'
            '{"status":"pulling x","digest":"sha256:x","total":10,"completed":4}\n'
            '{"status":"success"}\n',
            None,
        ),
        (200, '{"status":"pulling"}\n{"error":"file does not exist"}\n', "does not exist"),
        (200, '{"status":"pulling"}\n', "interrumpió"),
        (200, "no es json\n", "no válida"),
        (500, '{"error":"boom"}', "boom"),
    ],
)
def test_ollama_pull_stream(status: int, body: str, error: str | None) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.path == "/api/pull"
        return httpx.Response(status, content=body.encode())

    async def scenario() -> list[str]:
        provider = OllamaProvider("http://ollama", transport=httpx.MockTransport(handler))
        try:
            return [p.status async for p in provider.pull("m")]
        finally:
            await provider.aclose()

    if error is None:
        assert asyncio.run(scenario())[-1] == "success"
    else:
        with pytest.raises(ProviderError) as info:
            asyncio.run(scenario())
        assert error in str(info.value.detail)


def test_each_desktop_start_replaces_the_previous_session(
    client_factory: Callable[..., TestClient],
) -> None:
    token = "t" * 43
    client = client_factory(local_bootstrap_token=SecretStr(token))
    desktop_register(client, token)
    web = login(client, ADMIN_EMAIL, ADMIN_PASSWORD).json()
    # Un inicio de sesión con contraseña desde el escritorio (otro dispositivo, mismo nombre).
    typed = client.post(
        f"{API}/auth/login",
        json={
            "email": ADMIN_EMAIL,
            "password": ADMIN_PASSWORD,
            "device_name": "MILT Escritorio",
            "use_cookie": False,
        },
    ).json()
    sessions = []
    for _ in range(3):
        client.app.state.milt.local_bootstrap_consumed = False  # type: ignore[attr-defined]
        sessions.append(client.post(f"{API}/auth/local-exchange", json={"token": token}).json())
    h = auth_headers(sessions[-1]["access_token"])
    listed = client.get(f"{API}/sessions", headers=h).json()
    assert sum(s["device_name"] == "MILT Escritorio" for s in listed) == 1
    old = client.post(f"{API}/auth/refresh", json={"refresh_token": sessions[0]["refresh_token"]})
    assert old.status_code in (401, 409)
    typed_again = client.post(f"{API}/auth/refresh", json={"refresh_token": typed["refresh_token"]})
    assert typed_again.status_code == 401, "también se cierran las de contraseña del escritorio"
    # Las sesiones de otros dispositivos (navegador) no se tocan.
    me = client.get(f"{API}/auth/me", headers=auth_headers(web["access_token"]))
    assert me.status_code == 200


def desktop_register(client: TestClient, token: str) -> None:
    body = {"email": ADMIN_EMAIL, "password": ADMIN_PASSWORD, "display_name": "Ana"}
    response = client.post(f"{API}/auth/register", json=body, headers={"X-MILT-Bootstrap": token})
    assert response.status_code == 201, response.text


def test_desktop_first_admin_requires_the_bootstrap_token(
    client_factory: Callable[..., TestClient],
) -> None:
    token = "t" * 43
    client = client_factory(local_bootstrap_token=SecretStr(token), allow_registration=False)
    body = {"email": "intruso@x.local", "password": ADMIN_PASSWORD, "display_name": "X"}
    for headers in ({}, {"X-MILT-Bootstrap": "x" * 43}):
        denied = client.post(f"{API}/auth/register", json=body, headers=headers)
        assert denied.status_code == 403
    desktop_register(client, token)
    # El token no se gasta al registrar: luego sirve para entrar sin contraseña.
    assert client.post(f"{API}/auth/local-exchange", json={"token": token}).status_code == 200


def test_failed_exchange_does_not_burn_the_token(
    client_factory: Callable[..., TestClient], monkeypatch: pytest.MonkeyPatch
) -> None:
    from app.modules.auth.service import AuthService

    token = "t" * 43
    client = client_factory(local_bootstrap_token=SecretStr(token))
    desktop_register(client, token)

    async def broken(*_args: object, **_kwargs: object) -> None:
        raise RuntimeError("base de datos bloqueada")

    monkeypatch.setattr(AuthService, "_desktop_session", broken)
    with pytest.raises(RuntimeError):
        client.post(f"{API}/auth/local-exchange", json={"token": token})
    monkeypatch.undo()
    assert client.post(f"{API}/auth/local-exchange", json={"token": token}).status_code == 200
