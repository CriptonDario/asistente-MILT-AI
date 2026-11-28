import { QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { useSession } from "../../stores/session";
import type { ModelSetup, PullInfo, User } from "../../types/api";

const state = vi.hoisted(() => ({
  desktop: false,
  installed: false,
  setup: null as unknown,
  pull: null as unknown,
  start: vi.fn(async () => undefined),
  install: vi.fn(async () => undefined),
  pullModel: vi.fn(async (_model: string) => ({ pull: null })),
  cancel: vi.fn(async () => ({ pull: null })),
}));

vi.mock("../../lib/desktop", () => ({
  isDesktop: () => state.desktop,
  desktop: {
    ollamaInfo: async () => ({ installed: state.installed, can_install: true }),
    ollamaStart: state.start,
    ollamaInstall: state.install,
    ollamaDownloadPage: async () => undefined,
  },
}));
vi.mock("../../services/endpoints", async (original) => ({
  ...(await original<typeof import("../../services/endpoints")>()),
  modelsApi: {
    list: async () => [],
    setup: async () => state.setup,
    pullStatus: async () => ({ pull: state.pull }),
    pull: state.pullModel,
    cancelPull: state.cancel,
  },
}));

const { queryClient } = await import("../../app/queryClient");
const { SetupWizard } = await import("./SetupWizard");

const setup = (engine_ok: boolean, chat: boolean, embeddings: boolean): ModelSetup => ({
  engine_ok,
  engine_version: null,
  models: [
    { name: "qwen3:1.7b", purpose: "chat", installed: chat },
    { name: "nomic-embed-text", purpose: "embeddings", installed: embeddings },
  ],
});
const show = () =>
  render(
    <QueryClientProvider client={queryClient}>
      <SetupWizard />
    </QueryClientProvider>,
  );
const as = (role: "admin" | "user") =>
  useSession.setState({ status: "authenticated", user: { role } as User });

describe("SetupWizard", () => {
  beforeEach(() => {
    queryClient.clear();
    Object.assign(state, { desktop: false, installed: false, pull: null });
    as("admin");
  });

  it("no molesta si todo está instalado ni a quien no es administrador", async () => {
    state.setup = setup(true, true, true);
    const first = show();
    await new Promise((r) => setTimeout(r, 30));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    first.unmount();
    queryClient.clear();
    as("user");
    state.setup = setup(false, false, false);
    show();
    await new Promise((r) => setTimeout(r, 30));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("en el escritorio abre Ollama si está instalado y lo instala si no", async () => {
    state.desktop = true;
    state.installed = true;
    state.setup = setup(false, false, false);
    const first = show();
    await userEvent.click(await screen.findByRole("button", { name: "Abrir Ollama" }));
    expect(state.start).toHaveBeenCalled();
    first.unmount();
    queryClient.clear();
    state.installed = false;
    show();
    await userEvent.click(await screen.findByRole("button", { name: "Instalar Ollama" }));
    expect(state.install).toHaveBeenCalled();
  });

  it("descarga el modelo que falta y muestra el progreso con opción de cancelar", async () => {
    state.setup = setup(true, true, false);
    const first = show();
    const buttons = await screen.findAllByRole("button", { name: "Descargar" });
    expect(buttons).toHaveLength(1);
    await userEvent.click(buttons[0] as HTMLElement);
    expect(state.pullModel).toHaveBeenCalledWith("nomic-embed-text");
    first.unmount();
    queryClient.clear();
    state.pull = {
      model: "nomic-embed-text",
      status: "running",
      detail: "pulling",
      completed_bytes: 50,
      total_bytes: 200,
    } satisfies PullInfo;
    show();
    expect(await screen.findByRole("progressbar")).toHaveAttribute("aria-valuenow", "25");
    await userEvent.click(screen.getByRole("button", { name: "Cancelar" }));
    expect(state.cancel).toHaveBeenCalled();
  });

  it("muestra el motivo de un fallo, permite reanudar y se puede posponer", async () => {
    state.setup = setup(true, true, false);
    state.pull = {
      model: "nomic-embed-text",
      status: "error",
      detail: "sin espacio en disco",
      completed_bytes: 0,
      total_bytes: 0,
    } satisfies PullInfo;
    show();
    expect(await screen.findByText("sin espacio en disco")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Reanudar" })).toBeEnabled();
    await userEvent.click(screen.getByRole("button", { name: "Ahora no" }));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });
});
