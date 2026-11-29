// Sin consola en la versión publicada.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod backend;
mod ollama;

use std::path::PathBuf;

use backend::{Backend, Launch, Reply, Status};
use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Emitter, Manager, RunEvent, State, Url, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_opener::OpenerExt;

const BACKEND_EVENT: &str = "backend-status";

// ------------------------------------------------------------------ comandos (IPC)
// Todos en un hilo aparte (`async`): ninguno bloquea la ventana.
#[tauri::command(async)]
fn backend_status(backend: State<'_, Backend>) -> Status {
    backend.status()
}

#[tauri::command(async)]
fn backend_retry(backend: State<'_, Backend>) {
    backend.start();
}

/// Renueva la sesión. La respuesta no incluye el refresh token: se queda en este proceso.
#[tauri::command(async)]
fn session_refresh(backend: State<'_, Backend>) -> Result<Reply, String> {
    backend.refresh_session()
}

/// Tras iniciar sesión con contraseña: guarda su refresh token aquí.
#[tauri::command(async)]
fn session_login(backend: State<'_, Backend>, refresh_token: String) -> Result<(), String> {
    backend.accept_login(refresh_token)
}

#[tauri::command(async)]
fn session_logout(backend: State<'_, Backend>) {
    backend.sign_out();
}

/// Crear el primer administrador (el backend exige el token de arranque).
#[tauri::command(async)]
fn register_admin(backend: State<'_, Backend>, body: serde_json::Value) -> Result<Reply, String> {
    backend.register_admin(body)
}

#[tauri::command(async)]
fn ollama_info() -> ollama::OllamaInfo {
    ollama::info()
}

#[tauri::command(async)]
fn ollama_start() -> Result<(), String> {
    ollama::start()
}

#[tauri::command]
async fn ollama_install() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(ollama::install)
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command(async)]
fn ollama_download_page(app: AppHandle) {
    open_external(&app, ollama::DOWNLOAD_PAGE);
}

// ------------------------------------------------------------------ navegación
/// ¿Es una página de la propia interfaz? Cualquier otra cosa no se carga en la ventana:
/// solo el contenido empaquetado tiene acceso a los comandos.
fn is_app_url(url: &Url) -> bool {
    let target = if url.scheme() == "blob" {
        // Descargas generadas por la interfaz: blob:<origen>/<id>.
        match Url::parse(url.path()) {
            Ok(inner) => inner,
            Err(_) => return false,
        }
    } else {
        url.clone()
    };
    if target.scheme() == "tauri" && target.host_str() == Some("localhost") {
        return true;
    }
    let http = matches!(target.scheme(), "http" | "https");
    if http && target.host_str() == Some("tauri.localhost") && target.port().is_none() {
        return true;
    }
    cfg!(debug_assertions)
        && target.scheme() == "http"
        && target.host_str() == Some("localhost")
        && target.port() == Some(5173)
}

/// Enlaces externos: en el navegador del usuario y solo protocolos inofensivos.
fn is_safe_external(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https" | "mailto"))
}

fn open_external(app: &AppHandle, url: &str) {
    if is_safe_external(url) {
        let _ = app.opener().open_url(url, None::<&str>);
    }
}

// ------------------------------------------------------------------ arranque
fn launch(app: &AppHandle) -> tauri::Result<Launch> {
    if cfg!(debug_assertions) {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../backend");
        return Ok(Launch {
            program: root.join(".venv/Scripts/python.exe"),
            args: vec!["-m".into(), "app.desktop".into()],
            cwd: Some(root),
            dev: true,
        });
    }
    let dir = app.path().resource_dir()?.join("milt-backend");
    Ok(Launch {
        program: dir.join(if cfg!(windows) { "milt-backend.exe" } else { "milt-backend" }),
        args: vec![],
        cwd: Some(dir),
        dev: false,
    })
}

fn focus_main(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn main() {
    let app = tauri::Builder::default()
        // Debe ser el primero: una segunda copia solo enfoca la ventana existente.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| focus_main(app)))
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            backend_status,
            backend_retry,
            session_refresh,
            session_login,
            session_logout,
            register_admin,
            ollama_info,
            ollama_start,
            ollama_install,
            ollama_download_page,
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            let emitter = handle.clone();
            let backend = Backend::new(launch(&handle)?, move |status| {
                let _ = emitter.emit(BACKEND_EVENT, status);
            });
            app.manage(backend.clone());
            backend.start();

            let navigation = handle.clone();
            let windows = handle.clone();
            WebviewWindowBuilder::new(app, "main", WebviewUrl::default())
                .title("MILT AI")
                .inner_size(1180.0, 780.0)
                .min_inner_size(420.0, 560.0)
                .center()
                // La interfaz usa arrastrar y soltar de HTML para adjuntar documentos.
                .disable_drag_drop_handler()
                .on_navigation(move |url| {
                    let allowed = is_app_url(url);
                    if !allowed {
                        open_external(&navigation, url.as_str());
                    }
                    allowed
                })
                .on_new_window(move |url, _features| {
                    open_external(&windows, url.as_str());
                    NewWindowResponse::Deny
                })
                .build()?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("no se pudo iniciar MILT");

    app.run(|handle, event| {
        if let RunEvent::Exit = event {
            handle.state::<Backend>().stop();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_app_itself_can_be_loaded() {
        for ok in [
            "http://tauri.localhost/",
            "https://tauri.localhost/c/1",
            "tauri://localhost/",
            "blob:http://tauri.localhost/0b1c",
        ] {
            assert!(is_app_url(&Url::parse(ok).unwrap()), "{ok}");
        }
        for bad in [
            "https://malo.example/",
            "http://tauri.localhost.malo.example/",
            "http://tauri.localhost:8080/",
            "http://127.0.0.1:8765/",
            "http://localhost:3000/",
            "file:///C:/Windows/win.ini",
            "data:text/html,x",
            "javascript:alert(1)",
            "blob:https://malo.example/0b1c",
            "http://usuario@malo.example/tauri.localhost",
        ] {
            assert!(!is_app_url(&Url::parse(bad).unwrap()), "{bad}");
        }
    }

    #[test]
    fn external_links_are_limited_to_safe_schemes() {
        assert!(is_safe_external("https://ollama.com"));
        assert!(is_safe_external("mailto:a@b.c"));
        for bad in [
            "file:///C:/Windows/System32/calc.exe",
            "ms-settings:",
            "search-ms:query=x",
            "C:\\Windows\\System32\\calc.exe",
            "javascript:alert(1)",
            "",
        ] {
            assert!(!is_safe_external(bad), "{bad}");
        }
    }
}
