/**
 * Puente con la app de escritorio (Tauri). En el navegador, `isDesktop()` es falso y
 * ninguna de estas funciones se usa.
 */
import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

/** Estado del backend local (contrato con `Status` en desktop/src-tauri/src/backend.rs). */
export type BackendStatus =
  | { status: "starting" }
  | { status: "ready"; port: number }
  | { status: "failed"; detail: string };

export interface OllamaInfo {
  installed: boolean;
  can_install: boolean;
}

export interface NativeReply {
  status: number;
  body: unknown;
}

export const isDesktop = (): boolean => isTauri();

export const desktop = {
  backendStatus: () => invoke<BackendStatus>("backend_status"),
  onBackendStatus: (handler: (status: BackendStatus) => void) =>
    listen<BackendStatus>("backend-status", (event) => handler(event.payload)),
  retryBackend: () => invoke<void>("backend_retry"),
  /**
   * Renueva la sesión en el proceso nativo (con su refresh token o el token de arranque).
   * Los tokens de larga duración nunca llegan a la página. Falla si no hay conexión.
   */
  refreshSession: () => invoke<NativeReply>("session_refresh"),
  sessionLogin: (refreshToken: string) => invoke<void>("session_login", { refreshToken }),
  sessionLogout: () => invoke<void>("session_logout"),
  registerAdmin: (body: unknown) => invoke<NativeReply>("register_admin", { body }),
  ollamaInfo: () => invoke<OllamaInfo>("ollama_info"),
  ollamaStart: () => invoke<void>("ollama_start"),
  ollamaInstall: () => invoke<void>("ollama_install"),
  ollamaDownloadPage: () => invoke<void>("ollama_download_page"),
};
