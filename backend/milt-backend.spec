# PyInstaller: backend de MILT como proceso auxiliar de la app de escritorio.
#
#   uv run --extra voice pyinstaller milt-backend.spec --noconfirm
#
# Con MILT_BUILD_VOICE=0 se excluye el reconocimiento de voz (paquete más pequeño).
import os
import sys

sys.path.insert(0, SPECPATH)  # para que collect_submodules encuentre "app"

from PyInstaller.utils.hooks import collect_data_files, collect_submodules, copy_metadata

with_voice = os.environ.get("MILT_BUILD_VOICE", "1") != "0"

# Todos los archivos de datos de la aplicación (p. ej. las plantillas de los prompts).
datas = [("alembic.ini", "."), ("migrations", "migrations"), *collect_data_files("app")]
datas += copy_metadata("pydantic-settings")
hiddenimports = collect_submodules("app") + [
    # Se cargan por nombre en tiempo de ejecución.
    "aiosqlite",
    "sqlalchemy.dialects.sqlite.aiosqlite",
    "logging.config",
]
hiddenimports += collect_submodules("uvicorn")
excludes = ["tkinter", "pytest", "mypy", "IPython", "matplotlib", "asyncpg"]

if with_voice:
    datas += collect_data_files("faster_whisper")  # modelo VAD (silero)
    hiddenimports += ["faster_whisper", "av", "onnxruntime"]
else:
    excludes += ["faster_whisper", "ctranslate2", "av", "onnxruntime", "tokenizers"]

a = Analysis(
    ["app/desktop.py"],
    pathex=["."],
    datas=[d for d in datas if "__pycache__" not in d[0]],
    hiddenimports=hiddenimports,
    excludes=excludes,
    noarchive=False,
)
a.datas = [d for d in a.datas if "__pycache__" not in d[0]]

# Runtime de Visual C++: siempre el del sistema. PyInstaller toma el primero que encuentra en
# el PATH (p. ej. el de Java u Oracle) y, si es antiguo, ctranslate2 (voz) provoca una
# violación de acceso que tumba todo el backend.
system32 = os.path.join(os.environ["SYSTEMROOT"], "System32")
fixed = []
for dest, source, kind in a.binaries:
    name = os.path.basename(dest).lower()
    if os.path.dirname(dest) == "" and name.startswith(("msvcp140", "vcruntime140", "concrt140")):
        candidate = os.path.join(system32, name)
        if os.path.exists(candidate):
            source = candidate
    fixed.append((dest, source, kind))
a.binaries = fixed
pyz = PYZ(a.pure)
exe = EXE(
    pyz,
    a.scripts,
    [],
    exclude_binaries=True,
    name="milt-backend",
    # Consola: hacen falta stdin/stdout reales (protocolo). Tauri lo lanza sin ventana.
    console=True,
    upx=False,  # UPX provoca falsos positivos de antivirus
)
coll = COLLECT(exe, a.binaries, a.datas, name="milt-backend", upx=False)
