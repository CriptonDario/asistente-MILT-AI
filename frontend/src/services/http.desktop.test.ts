import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { apiBase, chatSocketUrl, setBackendPort } from "../lib/config";
import type { NativeReply } from "../lib/desktop";
import { useSession } from "../stores/session";

const native = vi.hoisted(() => ({
  replies: [] as (NativeReply | Error)[],
  loggedIn: [] as string[],
  loggedOut: 0,
  registered: [] as unknown[],
}));

vi.mock("../lib/desktop", () => ({
  isDesktop: () => true,
  desktop: {
    refreshSession: async () => {
      const next = native.replies.shift();
      if (!next || next instanceof Error) throw next ?? new Error("sin respuesta");
      return next;
    },
    sessionLogin: async (token: string) => {
      native.loggedIn.push(token);
    },
    sessionLogout: async () => {
      native.loggedOut += 1;
    },
    registerAdmin: async (body: unknown) => {
      native.registered.push(body);
      return { status: 403, body: { code: "forbidden", detail: "Sin token" } };
    },
  },
}));

const { ApiError, api, dropSession, refreshAccessToken } = await import("./http");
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
const session = (access: string): NativeReply => ({
  status: 200,
  body: { access_token: access, token_type: "bearer", expires_in: 900, user },
});

describe("sesión en la app de escritorio", () => {
  const fetchMock = vi.fn<typeof fetch>();

  beforeEach(() => {
    Object.assign(native, { replies: [], loggedIn: [], loggedOut: 0, registered: [] });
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

  it("la renovación la hace el proceso nativo: la página no hace la petición", async () => {
    native.replies.push(session("a1"));
    await expect(refreshAccessToken()).resolves.toBe("a1");
    expect(fetchMock).not.toHaveBeenCalled();
    expect(useSession.getState()).toMatchObject({ status: "authenticated", accessToken: "a1" });
  });

  it("un rechazo (4xx) cierra la sesión; un 5xx o estar sin conexión, no", async () => {
    useSession.setState({ status: "authenticated", accessToken: "a", expiresAt: 0, user });
    native.replies.push({ status: 503, body: {} }, new Error("reiniciándose"));
    await refreshAccessToken();
    await refreshAccessToken();
    expect(useSession.getState().status).toBe("authenticated");
    native.replies.push({ status: 401, body: {} });
    await refreshAccessToken();
    expect(useSession.getState().status).toBe("anonymous");
  });

  it("primer arranque sin administrador (409): pasa a la pantalla de configuración", async () => {
    native.replies.push({ status: 409, body: {} });
    await expect(refreshAccessToken()).resolves.toBeNull();
    expect(useSession.getState().status).toBe("anonymous");
  });

  it("iniciar sesión con contraseña entrega el refresh al proceso nativo, no a la página", async () => {
    fetchMock.mockResolvedValueOnce(
      new Response(
        JSON.stringify({
          access_token: "a",
          token_type: "bearer",
          expires_in: 900,
          refresh_token: "r-secreto",
          user,
        }),
        { status: 200, headers: { "Content-Type": "application/json" } },
      ),
    );
    const { acceptTokens } = await import("./http");
    await acceptTokens(await authApi.login({ email: "a@milt.local", password: "x" }));
    expect(JSON.parse(String(fetchMock.mock.calls[0]?.[1]?.body))).toMatchObject({
      use_cookie: false,
      platform: "windows",
    });
    expect(native.loggedIn).toEqual(["r-secreto"]);
    expect(JSON.stringify(useSession.getState())).not.toContain("r-secreto");
    fetchMock.mockResolvedValueOnce(new Response(null, { status: 204 }));
    await api("/x");
    expect(fetchMock.mock.calls[1]?.[1]?.credentials).toBe("omit");
    await dropSession();
    expect(native.loggedOut).toBe(1);
  });

  it("crear el administrador pasa por el proceso nativo y propaga sus errores", async () => {
    const body = { email: "a@milt.local", password: "x", display_name: "A" };
    const error = await authApi.register(body).catch((e: unknown) => e);
    expect(native.registered).toEqual([body]);
    expect(error).toBeInstanceOf(ApiError);
    expect((error as InstanceType<typeof ApiError>).status).toBe(403);
    expect(fetchMock).not.toHaveBeenCalled();
  });
});
