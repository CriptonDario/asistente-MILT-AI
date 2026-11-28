"""Bloqueo del directorio de datos: un solo backend local a la vez.

Qdrant embebido y las migraciones de SQLite no admiten dos procesos sobre la misma
carpeta (p. ej. la app de escritorio y el servidor de desarrollo). El bloqueo es del
sistema operativo: se libera solo aunque el proceso muera de golpe.
"""

from __future__ import annotations

import os
import sys
import time
from pathlib import Path


class DataDirInUseError(RuntimeError):
    def __init__(self, data_dir: Path) -> None:
        super().__init__(
            f"Otra instancia de MILT ya está usando {data_dir}. Ciérrala y vuelve a intentarlo."
        )


def _try_lock(fd: int) -> bool:
    if sys.platform == "win32":
        import msvcrt

        try:
            os.lseek(fd, 0, os.SEEK_SET)
            msvcrt.locking(fd, msvcrt.LK_NBLCK, 1)
        except OSError:
            return False
        return True
    import fcntl

    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        return False
    return True


class InstanceLock:
    def __init__(self, data_dir: Path) -> None:
        self.data_dir = data_dir
        self._fd: int | None = None

    def acquire(self, *, wait_seconds: float = 0.0) -> None:
        """Bloqueante (hasta ``wait_seconds``): al recargar en desarrollo, el proceso
        anterior puede tardar un momento en soltarlo."""
        self.data_dir.mkdir(parents=True, exist_ok=True)
        fd = os.open(self.data_dir / "milt.lock", os.O_RDWR | os.O_CREAT, 0o600)
        deadline = time.monotonic() + wait_seconds
        while not _try_lock(fd):
            if time.monotonic() >= deadline:
                os.close(fd)
                raise DataDirInUseError(self.data_dir)
            time.sleep(0.2)
        self._fd = fd

    def release(self) -> None:
        if self._fd is None:
            return
        os.close(self._fd)  # cerrar el descriptor libera el bloqueo
        self._fd = None
