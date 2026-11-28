import { useQuery } from "@tanstack/react-query";
import { Check, CircleDashed, Download, Play } from "lucide-react";
import { type ReactNode, useEffect, useState } from "react";
import { queryClient, queryKeys } from "../../app/queryClient";
import { useModelSetup, usePull } from "../../hooks/queries";
import { desktop, isDesktop } from "../../lib/desktop";
import { modelsApi } from "../../services/endpoints";
import { errorMessage } from "../../services/http";
import { useSession } from "../../stores/session";
import type { ModelSetup, PullInfo } from "../../types/api";
import { Button } from "../ui/Button";
import { Modal } from "../ui/Modal";
import { Spinner } from "../ui/Spinner";

const PURPOSE: Record<ModelSetup["models"][number]["purpose"], string> = {
  chat: "Conversación",
  embeddings: "Memoria y documentos",
};

/** Asistente de primer arranque: motor de IA y modelos necesarios (solo administradores). */
export function SetupWizard() {
  const isAdmin = useSession((s) => s.user?.role === "admin");
  const [dismissed, setDismissed] = useState(false);
  const setup = useModelSetup(isAdmin && !dismissed);
  const data = setup.data;
  const complete = data?.engine_ok && data.models.every((m) => m.installed);
  // Solo aparece si falta algo; una vez abierto se queda para mostrar que todo está listo.
  const [opened, setOpened] = useState(false);
  useEffect(() => {
    if (data && !complete) setOpened(true);
  }, [data, complete]);

  if (!isAdmin || dismissed || !opened || !data) return null;
  return (
    <SetupDialog setup={data} complete={Boolean(complete)} onClose={() => setDismissed(true)} />
  );
}

interface DialogProps {
  setup: ModelSetup;
  complete: boolean;
  onClose: () => void;
}

function SetupDialog({ setup, complete, onClose }: DialogProps) {
  const pullQuery = usePull(setup.engine_ok);
  const pull = pullQuery.data?.pull ?? null;
  const [error, setError] = useState<string | null>(null);
  const running = pull?.status === "running";

  // Al terminar una descarga cambian el estado y el catálogo de modelos.
  useEffect(() => {
    if (pull?.status !== "done") return;
    void queryClient.invalidateQueries({ queryKey: queryKeys.modelSetup });
    void queryClient.invalidateQueries({ queryKey: queryKeys.models });
  }, [pull?.status, pull?.model]);

  const run = async (action: () => Promise<unknown>) => {
    setError(null);
    try {
      await action();
    } catch (err) {
      setError(typeof err === "string" ? err : errorMessage(err));
    }
    void queryClient.invalidateQueries({ queryKey: queryKeys.pull });
  };

  return (
    <Modal
      title={complete ? "Todo listo" : "Prepara MILT"}
      onClose={onClose}
      footer={
        <Button variant={complete ? "primary" : "ghost"} onClick={onClose}>
          {complete ? "Empezar" : "Ahora no"}
        </Button>
      }
    >
      <p className="mb-4">
        {complete
          ? "El motor de IA y los modelos están instalados en tu equipo."
          : "MILT usa modelos de IA que se ejecutan en tu equipo. Solo hace falta conexión para descargarlos una vez."}
      </p>
      <ul className="space-y-2">
        <Step done={setup.engine_ok} title="Motor de IA (Ollama)">
          {!setup.engine_ok && <EngineActions run={run} />}
        </Step>
        {setup.models.map((model) => (
          <Step key={model.name} done={model.installed} title={PURPOSE[model.purpose]} detail={model.name}>
            {setup.engine_ok && !model.installed && (
              <ModelAction
                name={model.name}
                pull={pull?.model === model.name ? pull : null}
                busy={running}
                run={run}
              />
            )}
          </Step>
        ))}
      </ul>
      {error && (
        <p role="alert" className="mt-3 text-xs text-danger">
          {error}
        </p>
      )}
    </Modal>
  );
}

function Step(props: { done: boolean; title: string; detail?: string; children?: ReactNode }) {
  return (
    <li className="rounded-xl border border-border px-3 py-2.5">
      <div className="flex items-center gap-2.5">
        {props.done ? (
          <Check className="size-4 shrink-0 text-primary" aria-label="Instalado" />
        ) : (
          <CircleDashed className="size-4 shrink-0 text-muted" aria-label="Pendiente" />
        )}
        <span className="text-text">{props.title}</span>
        {props.detail && <span className="truncate font-mono text-xs">{props.detail}</span>}
      </div>
      {props.children}
    </li>
  );
}

type Run = (action: () => Promise<unknown>) => Promise<void>;

function EngineActions({ run }: { run: Run }) {
  const native = isDesktop();
  const info = useQuery({
    queryKey: ["ollama-info"],
    queryFn: desktop.ollamaInfo,
    enabled: native,
    refetchInterval: 5_000,
  });
  const [installing, setInstalling] = useState(false);

  if (!native) {
    return (
      <p className="mt-2 pl-6.5 text-xs">
        No responde. Ábrelo o instálalo desde{" "}
        <a
          className="underline"
          href="https://ollama.com/download"
          target="_blank"
          rel="noopener noreferrer"
        >
          ollama.com/download
        </a>
        .
      </p>
    );
  }
  if (info.data?.installed) {
    return (
      <div className="mt-2 pl-6.5">
        <Button
          size="sm"
          icon={<Play className="size-3.5" />}
          onClick={() => void run(desktop.ollamaStart)}
        >
          Abrir Ollama
        </Button>
      </div>
    );
  }
  const install = async () => {
    setInstalling(true);
    await run(desktop.ollamaInstall);
    setInstalling(false);
    void info.refetch();
  };
  return (
    <div className="mt-2 flex flex-wrap gap-2 pl-6.5">
      {info.data?.can_install && (
        <Button
          size="sm"
          variant="primary"
          disabled={installing}
          icon={installing ? <Spinner className="size-3.5" /> : <Download className="size-3.5" />}
          onClick={() => void install()}
        >
          {installing ? "Instalando…" : "Instalar Ollama"}
        </Button>
      )}
      <Button size="sm" variant="ghost" onClick={() => void run(desktop.ollamaDownloadPage)}>
        Descargar de su web
      </Button>
    </div>
  );
}

interface ModelActionProps {
  name: string;
  pull: PullInfo | null;
  /** Hay otra descarga en curso. */
  busy: boolean;
  run: Run;
}

function ModelAction({ name, pull, busy, run }: ModelActionProps) {
  if (pull?.status === "running") {
    const percent = pull.total_bytes
      ? Math.min(100, Math.floor((pull.completed_bytes / pull.total_bytes) * 100))
      : 0;
    return (
      <div className="mt-2 space-y-1.5 pl-6.5">
        <div
          role="progressbar"
          aria-label={`Descarga de ${name}`}
          aria-valuenow={percent}
          aria-valuemin={0}
          aria-valuemax={100}
          className="h-1.5 overflow-hidden rounded-full bg-surface-3"
        >
          <div className="h-full bg-primary transition-[width]" style={{ width: `${percent}%` }} />
        </div>
        <div className="flex items-center justify-between text-xs">
          <span>{pull.total_bytes ? `${percent} %` : "Preparando…"}</span>
          <button
            type="button"
            className="hover:text-text hover:underline"
            onClick={() => void run(modelsApi.cancelPull)}
          >
            Cancelar
          </button>
        </div>
      </div>
    );
  }
  return (
    <div className="mt-2 pl-6.5">
      {pull?.status === "error" && <p className="mb-1.5 text-xs text-danger">{pull.detail}</p>}
      <Button
        size="sm"
        variant="primary"
        disabled={busy}
        icon={<Download className="size-3.5" />}
        onClick={() => void run(() => modelsApi.pull(name))}
      >
        {pull?.status === "cancelled" || pull?.status === "error" ? "Reanudar" : "Descargar"}
      </Button>
    </div>
  );
}
