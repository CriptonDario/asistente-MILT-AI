# MILT AI: escritorio (Tauri 2)

Ventana nativa con la misma interfaz que la web. Lanza y vigila el backend local, que va incluido en el instalador: el usuario no necesita Python ni Node.

## Compilar

Requisitos: Rust (`winget install Rustlang.Rustup`), Visual Studio Build Tools con C++, WebView2, [uv](https://docs.astral.sh/uv/) y Node.js.

```powershell
.\scripts\build-desktop.ps1              # backend + interfaz + instalador NSIS
.\scripts\build-desktop.ps1 -NoVoice     # sin reconocimiento de voz (más pequeño)
.\scripts\build-desktop.ps1 -SkipBackend # reutiliza el backend ya empaquetado
```

El instalador queda en `desktop/src-tauri/target/release/bundle/nsis/`. Se instala solo para el usuario actual, sin permisos de administrador. No está firmado, así que SmartScreen avisará al abrirlo.

## Desarrollo

```powershell
cd desktop
corepack pnpm install
corepack pnpm tauri dev      # usa backend/.venv y el servidor de Vite
cd src-tauri; cargo test     # pruebas del supervisor y de la navegación
```

Cierra antes `scripts/dev.ps1`: solo un backend puede usar `%APPDATA%\MILT` a la vez (bloqueo `milt.lock`).

## Cómo funciona

```text
milt-desktop.exe (Rust)                       milt-backend.exe (PyInstaller)
  genera un token de un solo uso
  ── stdin:  {"token": "...", "dev": false} ─▶
                                               abre un puerto libre en 127.0.0.1
  ◀─ stdout: {"event":"ready","port":50123} ──
  sesión: el proceso nativo canjea el token y renueva la sesión;
          la página solo recibe el access token
  al cerrar: cierra stdin ───────────────────▶ apagado ordenado
```

- `src/backend.rs`: supervisor y sesión. Reinicia el backend si se cae (3 veces en 5 minutos), explica por qué no arranca y lo mete en un Job Object para que sus procesos mueran con la app.
- `src/ollama.rs`: detectar, abrir e instalar Ollama, siempre con programas y argumentos fijos.
- `src/main.rs`: ventana, comandos y navegación restringida a la propia interfaz.

Registro del backend: `%APPDATA%\MILT\logs\backend.log`.
