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

export const isDesktop = (): boolean => isTauri();

export const desktop = {
  backendStatus: () => invoke<BackendStatus>("backend_status"),
  onBackendStatus: (handler: (status: BackendStatus) => void) =>
    listen<BackendStatus>("backend-status", (event) => handler(event.payload)),
  retryBackend: () => invoke<void>("backend_retry"),
  /** Token de arranque: solo se puede obtener una vez por arranque del backend. */
  takeBootstrapToken: () => invoke<string | null>("take_bootstrap_token"),
  getRefreshToken: () => invoke<string | null>("get_refresh_token"),
  setRefreshToken: (token: string | null) => invoke<void>("set_refresh_token", { token }),
  ollamaInfo: () => invoke<OllamaInfo>("ollama_info"),
  ollamaStart: () => invoke<void>("ollama_start"),
  ollamaInstall: () => invoke<void>("ollama_install"),
  ollamaDownloadPage: () => invoke<void>("ollama_download_page"),
};
