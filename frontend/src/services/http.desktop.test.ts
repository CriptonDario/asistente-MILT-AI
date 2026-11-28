import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { apiBase, chatSocketUrl, setBackendPort } from "../lib/config";
import { useSession } from "../stores/session";

const native = vi.hoisted(() => ({
  refresh: null as string | null,
  bootstrap: null as string | null,
}));

vi.mock("../lib/desktop", () => ({
  isDesktop: () => true,
  desktop: {
    getRefreshToken: async () => native.refresh,
    setRefreshToken: async (token: string | null) => {
      native.refresh = token;
    },
    takeBootstrapToken: async () => {
      const token = native.bootstrap;
      native.bootstrap = null;
      return token;
    },
  },
}));

const { api, dropSession, refreshAccessToken } = await import("./http");
const { authApi } = await import("./endpoints");

const user = {
  id: "u1",
  email: "a@milt.local",
  display_name: "A",
  role: "admin",
  is_active: true,
  created_at: "2026-01-01T00:00:00Z",
  last_login_at: null,
} as const;

function tokens(access: string, refresh: string): Response {
  return new Response(
    JSON.stringify({
      access_token: access,
      token_type: "bearer",
      expires_in: 900,
      refresh_token: refresh,
      user,
    }),
    { status: 200, headers: { "Content-Type": "application/json" } },
  );
}

const body = (init?: RequestInit): unknown => JSON.parse(String(init?.body));

describe("sesión en la app de escritorio", () => {
  const fetchMock = vi.fn<typeof fetch>();

  beforeEach(() => {
    native.refresh = null;
    native.bootstrap = null;
    setBackendPort(50123);
    vi.stubGlobal("fetch", fetchMock);
    useSession.setState({ status: "loading", accessToken: null, expiresAt: null, user: null });
  });
  afterEach(() => {
    setBackendPort(null);
    fetchMock.mockReset();
    vi.unstubAllGlobals();
  });

  it("usa el puerto anunciado por el backend para HTTP y WebSocket", () => {
    expect(apiBase()).toBe("http://127.0.0.1:50123/api/v1");
    expect(chatSocketUrl()).toBe("ws://127.0.0.1:50123/api/v1/ws/chat");
  });

  it("al arrancar canjea el token de un solo uso y guarda el refresh fuera de la página", async () => {
    native.bootstrap = "arranque";
    fetchMock.mockResolvedValue(tokens("a1", "r1"));
    await expect(refreshAccessToken()).resolves.toBe("a1");
    const [url, init] = fetchMock.mock.calls[0] ?? [];
    expect(String(url)).toBe("http://127.0.0.1:50123/api/v1/auth/local-exchange");
    expect(body(init)).toEqual({ token: "arranque" });
    expect(init?.credentials).toBe("omit");
    expect(native.refresh).toBe("r1");
    expect(useSession.getState().status).toBe("authenticated");
  });

  it("al recargar la ventana renueva con el refresh guardado, sin token de arranque", async () => {
    native.refresh = "r1";
    fetchMock.mockResolvedValue(tokens("a2", "r2"));
    await refreshAccessToken();
    const [url, init] = fetchMock.mock.calls[0] ?? [];
    expect(String(url)).toContain("/auth/refresh");
    expect(body(init)).toEqual({ refresh_token: "r1" });
    expect(native.refresh).toBe("r2");
  });

  it("sin nada con qué renovar pide iniciar sesión sin llamar al servidor", async () => {
    await expect(refreshAccessToken()).resolves.toBeNull();
    expect(fetchMock).not.toHaveBeenCalled();
    expect(useSession.getState().status).toBe("anonymous");
  });

  it("primer arranque sin administrador (409): pasa a la pantalla de configuración", async () => {
    native.bootstrap = "arranque";
    fetchMock.mockResolvedValue(new Response("{}", { status: 409 }));
    await expect(refreshAccessToken()).resolves.toBeNull();
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(useSession.getState().status).toBe("anonymous");
  });

  it("un refresh rechazado se olvida; un fallo del servidor o de red no cierra la sesión", async () => {
    native.refresh = "r1";
    useSession.setState({ status: "authenticated", accessToken: "a", expiresAt: 0, user });
    fetchMock.mockResolvedValueOnce(new Response("{}", { status: 503 }));
    await refreshAccessToken();
    expect(native.refresh).toBe("r1");
    expect(useSession.getState().status).toBe("authenticated");
    fetchMock.mockRejectedValueOnce(new TypeError("backend reiniciándose"));
    await refreshAccessToken();
    expect(native.refresh).toBe("r1");
    fetchMock.mockResolvedValueOnce(new Response("{}", { status: 401 }));
    await refreshAccessToken();
    expect(native.refresh).toBeNull();
    expect(useSession.getState().status).toBe("anonymous");
  });

  it("inicia sesión como cliente nativo y las peticiones no envían cookies", async () => {
    fetchMock.mockResolvedValueOnce(tokens("a", "r"));
    await authApi.login({ email: "a@milt.local", password: "x" });
    expect(body(fetchMock.mock.calls[0]?.[1])).toMatchObject({
      use_cookie: false,
      platform: "windows",
    });
    fetchMock.mockResolvedValueOnce(new Response(null, { status: 204 }));
    await api("/x");
    expect(fetchMock.mock.calls[1]?.[1]?.credentials).toBe("omit");
    native.refresh = "r";
    await dropSession();
    expect(native.refresh).toBeNull();
  });
});
