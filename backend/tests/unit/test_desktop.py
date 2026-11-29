"""Arranque del backend como proceso auxiliar: protocolo, aislamiento y cierre."""

from __future__ import annotations

import io
import json
import os
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
from collections.abc import Iterator
from pathlib import Path
from typing import Any

import httpx
import pytest

from app.core.instance_lock import DataDirInUseError, InstanceLock
from app.desktop import HandshakeError, bind_socket, build_settings, read_handshake

BACKEND = Path(__file__).resolve().parents[2]
TOKEN = "t" * 43
#: Para probar el ejecutable congelado con las mismas pruebas (scripts/build-desktop.ps1).
FROZEN = os.environ.get("MILT_TEST_SIDECAR")


def test_handshake_validation() -> None:
    ok = json.dumps({"token": TOKEN, "dev": True}).encode() + b"\n"
    assert read_handshake(io.BytesIO(ok)) == (TOKEN, True)
    assert read_handshake(io.BytesIO(json.dumps({"token": TOKEN}).encode())) == (TOKEN, False)
    for bad in (b"", b"hola", b"[]", b"{}", json.dumps({"token": "corto"}).encode()):
        with pytest.raises(HandshakeError):
            read_handshake(io.BytesIO(bad))


def test_settings_ignore_hostile_environment(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("MILT_PROFILE", "server")
    monkeypatch.setenv("MILT_HOST", "0.0.0.0")  # noqa: S104 - valor hostil de prueba
    monkeypatch.setenv("MILT_CORS_ORIGINS", '["https://malo.example"]')
    monkeypatch.setenv("MILT_ALLOW_REGISTRATION", "true")
    settings = build_settings(TOKEN, dev=False, port=1234)
    assert settings.profile == "local" and settings.host == "127.0.0.1"
    assert settings.cors_origins == ["http://tauri.localhost", "tauri://localhost"]
    assert settings.allowed_hosts == ["127.0.0.1"] and not settings.allow_registration
    assert "http://localhost:5173" in build_settings(TOKEN, dev=True, port=1).cors_origins


def test_socket_is_local_and_exclusive() -> None:
    first = bind_socket()
    host, port = first.getsockname()
    assert host == "127.0.0.1" and port > 0
    second = bind_socket(port)  # el preferido está ocupado: usa otro
    assert second.getsockname()[1] != port
    if sys.platform == "win32":
        thief = socket.socket()
        thief.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        with pytest.raises(OSError, match=r"."):
            thief.bind(("127.0.0.1", port))
        thief.close()
    first.close()
    second.close()
    again = bind_socket(port)
    assert again.getsockname()[1] == port, "un reinicio conserva el puerto"
    again.close()


def test_instance_lock_is_exclusive(tmp_path: Path) -> None:
    lock = InstanceLock(tmp_path)
    lock.acquire()
    with pytest.raises(DataDirInUseError, match="Otra instancia"):
        InstanceLock(tmp_path).acquire()
    lock.release()
    other = InstanceLock(tmp_path)
    other.acquire()
    other.release()


class Sidecar:
    def __init__(self, data_dir: Path, *args: str) -> None:
        env = {**os.environ, "MILT_DATA_DIR": str(data_dir), "MILT_LLM_PROVIDER": "fake"}
        argv = [FROZEN] if FROZEN else [sys.executable, "-m", "app.desktop"]
        self.process = subprocess.Popen(  # noqa: S603 - intérprete propio
            [*argv, *args],
            cwd=BACKEND,
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )

    def hello(self, token: str = TOKEN) -> dict[str, Any]:
        assert self.process.stdin and self.process.stdout
        self.process.stdin.write(json.dumps({"token": token}).encode() + b"\n")
        self.process.stdin.flush()
        watchdog = threading.Timer(90, self.process.kill)
        watchdog.start()
        line = self.process.stdout.readline()
        watchdog.cancel()
        event: dict[str, Any] = json.loads(line)
        return event

    def stop(self) -> None:
        if self.process.poll() is None:
            self.process.kill()
        for stream in (self.process.stdin, self.process.stdout, self.process.stderr):
            if stream:
                stream.close()
        self.process.wait(10)


@pytest.fixture
def sidecars() -> Iterator[list[Sidecar]]:
    running: list[Sidecar] = []
    yield running
    for sidecar in running:
        sidecar.stop()


def request(port: int, path: str, body: dict[str, Any] | None = None, **headers: str) -> Any:
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(
        f"http://127.0.0.1:{port}/api/v1{path}",
        data=data,
        headers={"Content-Type": "application/json", **headers},
    )
    return urllib.request.urlopen(req, timeout=20)  # noqa: S310


def upload_and_wait(port: int, headers: dict[str, str]) -> str:
    base = f"http://127.0.0.1:{port}/api/v1/documents"
    files = {"file": ("nota.txt", b"La ferreteria vende tornillos.", "text/plain")}
    doc = httpx.post(base, files=files, headers=headers, timeout=20).json()["document"]
    for _ in range(80):
        doc = httpx.get(f"{base}/{doc['id']}", headers=headers, timeout=20).json()
        if doc["status"] not in ("pending", "processing"):
            break
        time.sleep(0.5)
    return str(doc["status"])


def test_sidecar_end_to_end(tmp_path: Path, sidecars: list[Sidecar]) -> None:
    data_dir = tmp_path / "datos"
    sidecar = Sidecar(data_dir)
    sidecars.append(sidecar)
    event = sidecar.hello()
    assert event["event"] == "ready", event
    port = event["port"]
    with request(port, "/health") as response:
        assert response.status == 200
        assert "server" not in {k.lower() for k in response.headers}
    # CORS: la interfaz de escritorio sí; un sitio cualquiera no.
    with request(port, "/health", Origin="http://tauri.localhost") as response:
        assert response.headers["access-control-allow-origin"] == "http://tauri.localhost"
    with request(port, "/health", Origin="https://malo.example") as response:
        assert response.headers["access-control-allow-origin"] is None
    with pytest.raises(urllib.error.HTTPError) as denied:
        request(port, "/health", Host="malo.example")
    assert denied.value.code == 400

    # Primer arranque: crear administrador y canjear el token de un solo uso.
    admin = {"email": "a@milt.local", "display_name": "Ana", "password": "Clave-Segura-2026-x"}
    with pytest.raises(urllib.error.HTTPError) as unclaimed:
        request(port, "/auth/register", admin)  # sin el token de arranque: no
    assert unclaimed.value.code == 403
    request(port, "/auth/register", admin, **{"X-MILT-Bootstrap": TOKEN}).close()
    with request(port, "/auth/local-exchange", {"token": TOKEN}) as response:
        assert json.load(response)["refresh_token"]
    with pytest.raises(urllib.error.HTTPError) as reused:
        request(port, "/auth/local-exchange", {"token": TOKEN})
    assert reused.value.code == 401

    # Un proceso hijo (parseo aislado) arranca aunque un hilo esté leyendo stdin.
    with request(port, "/auth/login", {k: admin[k] for k in ("email", "password")}) as response:
        bearer = {"Authorization": "Bearer " + json.load(response)["access_token"]}
    assert upload_and_wait(port, bearer) == "ready"

    # Una segunda instancia sobre los mismos datos se niega con un mensaje claro.
    second = Sidecar(data_dir)
    sidecars.append(second)
    clash = second.hello()
    assert clash["event"] == "error" and "Otra instancia" in clash["detail"]
    assert second.process.wait(20) == 2

    # El padre desaparece (cierra la tubería): el backend se apaga solo y en orden.
    assert sidecar.process.stdin is not None
    started = time.monotonic()
    sidecar.process.stdin.close()
    assert sidecar.process.wait(20) == 0
    assert time.monotonic() - started < 12
    log = (data_dir / "logs" / "backend.log").read_text(encoding="utf-8")
    assert "startup" in log and "shutdown" in log
    assert TOKEN not in log, "el token de arranque no se registra"


def test_startup_failure_is_announced(tmp_path: Path, sidecars: list[Sidecar]) -> None:
    # La base de datos no se puede abrir: el padre recibe el motivo, no un silencio.
    (tmp_path / "milt.db").mkdir()
    sidecar = Sidecar(tmp_path)
    sidecars.append(sidecar)
    event = sidecar.hello()
    assert event["event"] == "error" and "backend.log" in event["detail"]
    assert sidecar.process.wait(20) != 0


def test_missing_packaged_resources_fail_at_startup(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Si el ejecutable se empaqueta sin las plantillas, debe fallar al arrancar (con un
    # motivo claro), no con «Error interno» al enviar el primer mensaje.
    from app.agents import profiles

    profiles._load_template.cache_clear()
    monkeypatch.setattr(profiles, "_PROMPTS_DIR", tmp_path / "no-existe")
    with pytest.raises(FileNotFoundError):
        profiles.check_resources()
    profiles._load_template.cache_clear()
    monkeypatch.undo()
    profiles.check_resources()
