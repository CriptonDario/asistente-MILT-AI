//! Detección, arranque e instalación de Ollama. Programas y argumentos fijos: la interfaz
//! solo puede pedir la acción, no elegir qué se ejecuta.

use std::path::PathBuf;
use std::process::Command;

use serde::Serialize;

pub const DOWNLOAD_PAGE: &str = "https://ollama.com/download";

#[derive(Serialize)]
pub struct OllamaInfo {
    installed: bool,
    can_install: bool,
}

fn local_app_data() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
}

fn existing(paths: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    paths.into_iter().find(|p| p.is_file())
}

fn install_dir() -> Option<PathBuf> {
    local_app_data().map(|d| d.join("Programs").join("Ollama"))
}

fn winget() -> Option<PathBuf> {
    existing([local_app_data()?.join("Microsoft").join("WindowsApps").join("winget.exe")]).or_else(
        || {
            // Los alias de ejecución son puntos de reanálisis: `is_file` puede dar falso.
            let alias = local_app_data()?
                .join("Microsoft")
                .join("WindowsApps")
                .join("winget.exe");
            alias.symlink_metadata().ok().map(|_| alias)
        },
    )
}

pub fn info() -> OllamaInfo {
    let installed = install_dir().is_some_and(|d| d.join("ollama.exe").is_file());
    OllamaInfo { installed, can_install: winget().is_some() }
}

/// Abre Ollama (la app de bandeja o, si no está, el servidor sin ventana).
pub fn start() -> Result<(), String> {
    let dir = install_dir().ok_or("No se encuentra la carpeta de usuario.")?;
    let tray = dir.join("ollama app.exe");
    let mut command = if tray.is_file() {
        Command::new(tray)
    } else {
        let mut server = Command::new(dir.join("ollama.exe"));
        server.arg("serve");
        server
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("No se pudo abrir Ollama: {e}"))
}

/// Instala Ollama con winget en una ventana visible (bloqueante).
pub fn install() -> Result<(), String> {
    let winget = winget().ok_or("winget no está disponible en este equipo.")?;
    let mut command = Command::new(winget);
    command.args([
        "install",
        "--id",
        "Ollama.Ollama",
        "--exact",
        "--source",
        "winget",
        "--accept-package-agreements",
        "--accept-source-agreements",
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        command.creation_flags(CREATE_NEW_CONSOLE);
    }
    let status = command
        .status()
        .map_err(|e| format!("No se pudo ejecutar winget: {e}"))?;
    if status.success() || info().installed {
        Ok(())
    } else {
        Err("La instalación no se completó. Puedes descargar Ollama desde su web.".into())
    }
}
