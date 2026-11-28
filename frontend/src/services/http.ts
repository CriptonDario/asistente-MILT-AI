import { apiBase } from "../lib/config";
import { desktop, isDesktop } from "../lib/desktop";
import { useSession } from "../stores/session";
import type { ProblemDetails, TokenResponse } from "../types/api";

/** Error de la API con el código estable del backend (RFC 9457). */
export class ApiError extends Error {
  readonly status: number;
  readonly code: string;
  readonly detail: string | null;
  readonly errors: ProblemDetails["errors"];

  constructor(status: number, problem: Partial<ProblemDetails>) {
    super(problem.detail || problem.title || `Error HTTP ${status}`);
    this.name = "ApiError";
    this.status = status;
    this.code = problem.code ?? "http_error";
    this.detail = problem.detail ?? null;
    this.errors = problem.errors;
  }
}

export function errorMessage(error: unknown): string {
  if (error instanceof ApiError) {
    if (error.code === "validation_error" && error.errors?.length) {
      return error.errors.map((e) => e.msg).join(". ");
    }
    return error.message;
  }
  if (error instanceof TypeError) return "No se puede conectar con el servidor de MILT.";
  return error instanceof Error ? error.message : "Error desconocido.";
}

// --------------------------------------------------------------- refresh token
let refreshInFlight: Promise<string | null> | null = null;

/** Cabecera anti-CSRF que el backend exige al renovar con cookie. */
export const CSRF_HEADERS = { "X-MILT-Client": "web" } as const;

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

/** Guarda una sesión nueva o renovada (en el escritorio, también su refresh token). */
export async function acceptTokens(tokens: TokenResponse): Promise<void> {
  if (isDesktop() && tokens.refresh_token) await desktop.setRefreshToken(tokens.refresh_token);
  useSession.getState().setSession(tokens);
}

/** Cierra la sesión local y olvida el refresh token del escritorio. */
export async function dropSession(): Promise<void> {
  useSession.getState().clear();
  if (isDesktop()) await desktop.setRefreshToken(null);
}

function postAuth(path: string, body?: unknown): Promise<Response> {
  return fetch(`${apiBase()}${path}`, {
    method: "POST",
    // El escritorio no usa cookies: la interfaz y el backend son orígenes distintos.
    credentials: isDesktop() ? "omit" : "include",
    headers: body
      ? { ...CSRF_HEADERS, "Content-Type": "application/json" }
      : { ...CSRF_HEADERS },
    ...(body ? { body: JSON.stringify(body) } : {}),
  });
}

/** Petición que renueva la sesión, o ``null`` si no hay con qué (escritorio sin sesión). */
async function refreshRequest(): Promise<Response | null> {
  if (!isDesktop()) return postAuth("/auth/refresh");
  const refreshToken = await desktop.getRefreshToken();
  if (refreshToken) return postAuth("/auth/refresh", { refresh_token: refreshToken });
  // Primera carga: se canjea el token de arranque (un solo uso) por una sesión.
  const bootstrap = await desktop.takeBootstrapToken();
  return bootstrap ? postAuth("/auth/local-exchange", { token: bootstrap }) : null;
}

async function doRefresh(attempt = 0): Promise<string | null> {
  try {
    const response = await refreshRequest();
    if (!response) {
      useSession.getState().clear();
      return null;
    }
    if (response.status === 409 && attempt === 0 && !isDesktop()) {
      // Otra pestaña acaba de rotar el token: la cookie ya es la nueva, se reintenta.
      await sleep(400);
      return doRefresh(1);
    }
    if (!response.ok) {
      // Un fallo del servidor (5xx) no invalida la sesión; un rechazo (4xx), sí.
      if (response.status < 500) await dropSession();
      return null;
    }
    const tokens = (await response.json()) as TokenResponse;
    await acceptTokens(tokens);
    return tokens.access_token;
  } catch {
    // Sin red: no se cierra la sesión local, simplemente no hay token nuevo.
    return null;
  }
}

/**
 * Renueva el access token usando la cookie HttpOnly.
 *
 * Es *single-flight*: varias peticiones con 401 simultáneas comparten una sola
 * renovación. Entre pestañas se serializa con Web Locks, porque reutilizar un
 * refresh token ya rotado hace que el backend revoque la sesión entera.
 */
export function refreshAccessToken(): Promise<string | null> {
  if (!refreshInFlight) {
    const run = (): Promise<string | null> => doRefresh();
    const locked: Promise<string | null> =
      typeof navigator !== "undefined" && navigator.locks
        ? navigator.locks.request("milt-refresh", run).then((token) => token)
        : run();
    refreshInFlight = locked.finally(() => {
      refreshInFlight = null;
    });
  }
  return refreshInFlight;
}

/** Devuelve un access token válido, renovándolo si caduca en menos de 30 s. */
export async function getFreshToken(): Promise<string | null> {
  const { accessToken, expiresAt } = useSession.getState();
  if (accessToken && expiresAt && expiresAt - Date.now() > 30_000) return accessToken;
  return refreshAccessToken();
}

// --------------------------------------------------------------- petición base
export interface RequestOptions {
  method?: "GET" | "POST" | "PATCH" | "PUT" | "DELETE";
  body?: unknown;
  query?: Record<string, string | number | boolean | null | undefined>;
  signal?: AbortSignal;
  /** Adjuntar el access token (por defecto sí). */
  auth?: boolean;
  /** "blob" para descargas binarias; por defecto se decide por el Content-Type. */
  responseType?: "auto" | "blob";
}

function buildUrl(path: string, query?: RequestOptions["query"]): string {
  const url = `${apiBase()}${path}`;
  if (!query) return url;
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) {
    if (value !== undefined && value !== null && value !== "") params.set(key, String(value));
  }
  const qs = params.toString();
  return qs ? `${url}?${qs}` : url;
}

async function parseError(response: Response): Promise<ApiError> {
  try {
    return new ApiError(response.status, (await response.json()) as ProblemDetails);
  } catch {
    return new ApiError(response.status, { title: response.statusText });
  }
}

export async function api<T>(path: string, options: RequestOptions = {}): Promise<T> {
  const { method = "GET", body, query, signal, auth = true, responseType = "auto" } = options;

  const isForm = body instanceof FormData;
  const send = (token: string | null): Promise<Response> => {
    const headers: Record<string, string> = { Accept: "application/json" };
    // Con FormData el navegador fija el Content-Type multipart con su boundary.
    if (body !== undefined && !isForm) headers["Content-Type"] = "application/json";
    if (auth && token) headers.Authorization = `Bearer ${token}`;
    let payload: BodyInit | undefined;
    if (isForm) payload = body;
    else if (body !== undefined) payload = JSON.stringify(body);
    return fetch(buildUrl(path, query), {
      method,
      headers,
      body: payload,
      credentials: isDesktop() ? "omit" : "include",
      signal,
    });
  };

  let response = await send(auth ? useSession.getState().accessToken : null);
  if (response.status === 401 && auth) {
    const token = await refreshAccessToken();
    if (token) response = await send(token);
  }
  if (!response.ok) throw await parseError(response);
  if (response.status === 204) return undefined as T;
  if (responseType === "blob") return (await response.blob()) as T;
  const type = response.headers.get("content-type") ?? "";
  if (type.includes("json")) return (await response.json()) as T;
  return (await response.text()) as T;
}
