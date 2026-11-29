"""Arranque del backend como proceso auxiliar de la app de escritorio (Tauri).

Protocolo con el proceso padre, por tuberías privadas (no por red ni por variables de
entorno, que otros procesos del usuario pueden leer):

- El padre escribe en ``stdin`` una línea JSON: ``{"token": "...", "dev": false}``.
- El backend elige un puerto libre en 127.0.0.1 y, cuando ya atiende peticiones, escribe
  en ``stdout`` una línea JSON: ``{"event": "ready", "port": 50123}`` (o
  ``{"event": "error", "detail": "..."}``). Como es él quien abre el puerto y lo anuncia
  por su tubería, ningún otro proceso puede hacerse pasar por el backend.
- Si el padre cierra ``stdin`` (cierre normal o caída), el backend se apaga solo.

Los registros van a ``<data_dir>/logs/backend.log``.
"""

from __future__ import annotations

import argparse
import asyncio
import contextlib
import faulthandler
import json
import multiprocessing
import os
import socket
import sys
import threading
from pathlib import Path
from typing import TYPE_CHECKING, Any, BinaryIO

if TYPE_CHECKING:
    from app.core.config import Settings

#: Orígenes de la interfaz empaquetada (Windows; macOS/Linux).
TAURI_ORIGINS = ["http://tauri.localhost", "tauri://localhost"]
DEV_ORIGINS = ["http://localhost:5173", "http://127.0.0.1:5173"]
MAX_LOG_BYTES = 5 * 1024 * 1024
SHUTDOWN_GRACE_SECONDS = 15.0


class HandshakeError(ValueError):
    pass


def read_handshake(stream: BinaryIO) -> tuple[str, bool]:
    line = stream.readline(4096)
    try:
        data = json.loads(line)
    except ValueError as exc:
        raise HandshakeError("Saludo de arranque no válido.") from exc
    token = data.get("token") if isinstance(data, dict) else None
    if not isinstance(token, str) or len(token) < 32:
        raise HandshakeError("El token de arranque falta o es demasiado corto.")
    return token, data.get("dev") is True


def build_settings(token: str, *, dev: bool, port: int) -> Settings:
    """Ajustes fijos del escritorio: no dependen de un ``.env`` ni del entorno."""
    from pydantic import SecretStr

    from app.core.config import Settings

    return Settings(
        _env_file=None,
        profile="local",
        env="production",
        host="127.0.0.1",
        port=port,
        database_url=None,
        vector_url=None,
        allowed_hosts=["127.0.0.1"],
        cors_origins=TAURI_ORIGINS + (DEV_ORIGINS if dev else []),
        allow_registration=False,
        local_bootstrap_token=SecretStr(token),
    )


def bind_socket(hint: int = 0) -> socket.socket:
    """Puerto en 127.0.0.1. ``hint``: el anterior, para que un reinicio no cambie la URL."""
    for port in (hint, 0) if hint else (0,):
        sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        if sys.platform == "win32":
            # Sin esto, otro proceso con SO_REUSEADDR podría abrir el mismo puerto.
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
        try:
            sock.bind(("127.0.0.1", port))
        except OSError:
            sock.close()
            continue
        return sock
    raise OSError("No hay ningún puerto local disponible.")


def take_stdin() -> BinaryIO:
    """Copia privada (no heredable) de ``stdin``; el descriptor 0 pasa a ser NUL.

    Un hilo queda leyendo esta tubería de forma bloqueante. Si los procesos hijos (parseo
    de documentos, scripts) heredasen ese mismo manejador, en Windows se quedarían
    colgados al arrancar: las operaciones sobre una tubería síncrona se encolan.
    """
    private = os.fdopen(os.dup(0), "rb", buffering=0)
    null = os.open(os.devnull, os.O_RDONLY)
    os.dup2(null, 0)
    os.close(null)
    return private


def redirect_output(log_dir: Path) -> None:
    """Todo lo que se imprima (también librerías nativas) va al archivo de registro."""
    log_dir.mkdir(parents=True, exist_ok=True)
    log_file = log_dir / "backend.log"
    if log_file.exists() and log_file.stat().st_size > MAX_LOG_BYTES:
        log_file.replace(log_dir / "backend.log.1")
    fd = os.open(log_file, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
    os.dup2(fd, 1)
    os.dup2(fd, 2)
    os.close(fd)
    sys.stdout = open(1, "w", encoding="utf-8", buffering=1, closefd=False)  # noqa: SIM115
    sys.stderr = open(2, "w", encoding="utf-8", buffering=1, closefd=False)  # noqa: SIM115
    faulthandler.enable(sys.stderr)  # un fallo en una librería nativa deja rastro


class Announcer:
    """Escribe eventos en el ``stdout`` original, reservado al protocolo."""

    def __init__(self, fd: int) -> None:
        self._fd = fd

    def send(self, **event: Any) -> None:
        line = json.dumps(event, ensure_ascii=True) + "\n"
        with contextlib.suppress(OSError):  # el padre puede no estar ya
            os.write(self._fd, line.encode("ascii"))


def _serve(settings: Settings, sock: socket.socket, announcer: Announcer, stdin: BinaryIO) -> int:
    import uvicorn

    from app.main import create_app

    config = uvicorn.Config(
        create_app(settings),
        log_config=None,
        access_log=False,
        timeout_graceful_shutdown=5,
        server_header=False,
    )

    class DesktopServer(uvicorn.Server):
        async def startup(self, sockets: list[socket.socket] | None = None) -> None:
            await super().startup(sockets=sockets)
            if self.started:
                announcer.send(event="ready", port=settings.port)

    server = DesktopServer(config)

    def watch_parent() -> None:
        while stdin.read(1):
            pass
        server.should_exit = True
        # Último recurso: si algo impide el cierre ordenado, no queda un proceso huérfano.
        timer = threading.Timer(SHUTDOWN_GRACE_SECONDS, os._exit, args=(1,))
        timer.daemon = True
        timer.start()

    threading.Thread(target=watch_parent, name="parent-watch", daemon=True).start()
    try:
        asyncio.run(server.serve(sockets=[sock]))
    except SystemExit as exc:  # uvicorn sale así si la aplicación no llega a arrancar
        return exc.code if isinstance(exc.code, int) else 1
    return 0 if server.started else 1


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="milt-backend")
    parser.add_argument("--port-hint", type=int, default=0)
    args = parser.parse_args(argv)

    announcer = Announcer(os.dup(1))
    stdin = take_stdin()
    try:
        token, dev = read_handshake(stdin)
        from app.core.config import default_data_dir
        from app.core.instance_lock import DataDirInUseError, InstanceLock

        sock = bind_socket(args.port_hint)
        settings = build_settings(token, dev=dev, port=sock.getsockname()[1])
        data_dir = settings.data_dir or default_data_dir()
        data_dir.mkdir(parents=True, exist_ok=True)
        # Se comprueba antes de importar el resto, para dar un error claro y rápido.
        from app.agents.profiles import check_resources

        check_resources()  # recursos empaquetados completos
        lock = InstanceLock(data_dir)
        lock.acquire(wait_seconds=5)
        lock.release()  # lo vuelve a tomar la aplicación al arrancar
        os.chdir(data_dir)
        redirect_output(data_dir / "logs")
    except (HandshakeError, DataDirInUseError, OSError) as exc:
        announcer.send(event="error", detail=str(exc))
        return 2
    try:
        code = _serve(settings, sock, announcer, stdin)
    except Exception as exc:
        announcer.send(event="error", detail=f"El servidor local falló: {type(exc).__name__}")
        raise
    if code:
        announcer.send(
            event="error", detail="El servidor local no pudo iniciarse. Revisa logs/backend.log."
        )
    return code


if __name__ == "__main__":
    # Imprescindible en el ejecutable congelado: el parseo aislado de documentos lanza
    # procesos hijos que vuelven a entrar por aquí.
    multiprocessing.freeze_support()
    sys.exit(main())
