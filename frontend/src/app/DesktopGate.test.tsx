import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { apiBase, setBackendPort } from "../lib/config";
import type { BackendStatus } from "../lib/desktop";

const native = vi.hoisted(() => ({
  desktop: true,
  status: { status: "starting" } as BackendStatus,
  handler: null as ((status: BackendStatus) => void) | null,
  retry: vi.fn(async () => undefined),
  unlisten: vi.fn(),
}));

vi.mock("../lib/desktop", () => ({
  isDesktop: () => native.desktop,
  desktop: {
    backendStatus: async () => native.status,
    onBackendStatus: async (handler: (status: BackendStatus) => void) => {
      native.handler = handler;
      return native.unlisten;
    },
    retryBackend: native.retry,
  },
}));

const { DesktopGate } = await import("./DesktopGate");
const emit = (status: BackendStatus) => act(() => native.handler?.(status));
const App = () => (
  <DesktopGate>
    <textarea aria-label="mensaje" />
  </DesktopGate>
);

describe("DesktopGate", () => {
  afterEach(() => {
    native.desktop = true;
    native.status = { status: "starting" };
    setBackendPort(null);
  });

  it("en el navegador no interviene", () => {
    native.desktop = false;
    render(<App />);
    expect(screen.getByLabelText("mensaje")).toBeInTheDocument();
  });

  it("espera al backend, fija el puerto y muestra la interfaz", async () => {
    const view = render(<App />);
    expect(screen.getByText("Iniciando MILT…")).toBeInTheDocument();
    await act(async () => undefined);
    emit({ status: "ready", port: 50001 });
    expect(screen.getByLabelText("mensaje")).toBeInTheDocument();
    expect(apiBase()).toBe("http://127.0.0.1:50001/api/v1");
    view.unmount();
    await act(async () => undefined);
    expect(native.unlisten).toHaveBeenCalled();
  });

  it("si el backend ya estaba listo antes de escuchar, también arranca", async () => {
    native.status = { status: "ready", port: 50002 };
    render(<App />);
    expect(await screen.findByLabelText("mensaje")).toBeInTheDocument();
  });

  it("si el backend se cae después, conserva lo escrito y cambia al nuevo puerto", async () => {
    native.status = { status: "ready", port: 50003 };
    render(<App />);
    const box = await screen.findByLabelText("mensaje");
    await userEvent.type(box, "a medias");
    emit({ status: "starting" });
    expect(screen.getByText(/Reconectando/)).toBeInTheDocument();
    expect(screen.getByLabelText("mensaje")).toHaveValue("a medias");
    emit({ status: "ready", port: 50004 });
    expect(screen.queryByText(/Reconectando/)).not.toBeInTheDocument();
    expect(apiBase()).toContain(":50004/");
  });

  it("explica por qué no arranca y permite reintentar", async () => {
    native.status = { status: "failed", detail: "Otra instancia de MILT ya está usando los datos." };
    render(<App />);
    expect(await screen.findByRole("alert")).toHaveTextContent("Otra instancia");
    await userEvent.click(screen.getByRole("button", { name: "Reintentar" }));
    expect(native.retry).toHaveBeenCalled();
  });
});
