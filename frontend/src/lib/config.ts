const DEFAULT_BASE: string = import.meta.env.VITE_API_BASE ?? "/api/v1";

let base = DEFAULT_BASE;

/**
 * Base de la API. En el navegador es relativa (Vite hace de proxy de /api en desarrollo);
 * en la app de escritorio apunta al puerto que anuncia el backend local.
 */
export function apiBase(): string {
  return base;
}

export function setBackendPort(port: number | null): void {
  base = port === null ? DEFAULT_BASE : `http://127.0.0.1:${port}/api/v1`;
}

/** URL del WebSocket de chat, derivada de la base (relativa o absoluta). */
export function chatSocketUrl(): string {
  const url = new URL(base, window.location.href);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  url.pathname = `${url.pathname.replace(/\/$/, "")}/ws/chat`;
  return url.toString();
}
