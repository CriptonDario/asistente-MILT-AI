import { RotateCw } from "lucide-react";
import { type ReactNode, useEffect, useState } from "react";
import { Button } from "../components/ui/Button";
import { Logo } from "../components/ui/Logo";
import { Spinner } from "../components/ui/Spinner";
import { setBackendPort } from "../lib/config";
import { type BackendStatus, desktop, isDesktop } from "../lib/desktop";

/**
 * En la app de escritorio espera a que el backend local esté listo antes de mostrar la
 * interfaz. Si después se cae, la mantiene en pantalla (no se pierde lo escrito) y avisa.
 */
export function DesktopGate({ children }: { children: ReactNode }) {
  return isDesktop() ? <Gate>{children}</Gate> : children;
}

function Gate({ children }: { children: ReactNode }) {
  const [backend, setBackend] = useState<BackendStatus>({ status: "starting" });
  const [opened, setOpened] = useState(false);

  useEffect(() => {
    let alive = true;
    const apply = (status: BackendStatus) => {
      if (!alive) return;
      if (status.status === "ready") {
        setBackendPort(status.port);
        setOpened(true);
      }
      setBackend(status);
    };
    // Primero se escucha y luego se pregunta: así no se pierde ningún cambio intermedio.
    const subscription = desktop.onBackendStatus(apply);
    subscription
      .then(() => desktop.backendStatus())
      .then(apply)
      .catch(() => apply({ status: "failed", detail: "No se puede comunicar con MILT." }));
    return () => {
      alive = false;
      void subscription.then((unlisten) => unlisten()).catch(() => undefined);
    };
  }, []);

  if (!opened) {
    return (
      <div className="flex h-full flex-col items-center justify-center gap-5 px-6 text-center">
        <Logo size={56} active={backend.status === "starting"} />
        {backend.status === "failed" ? (
          <Failure detail={backend.detail} />
        ) : (
          <p role="status" className="text-sm text-muted">
            Iniciando MILT…
          </p>
        )}
      </div>
    );
  }

  return (
    <>
      {children}
      {backend.status !== "ready" && (
        <div
          role="status"
          className="fixed inset-x-0 top-3 z-50 mx-auto flex w-fit items-center gap-3 rounded-xl border border-border bg-surface px-4 py-2 text-sm shadow-panel"
        >
          {backend.status === "starting" ? (
            <>
              <Spinner className="size-4" /> Reconectando con MILT…
            </>
          ) : (
            <>
              <span className="text-danger">{backend.detail}</span>
              <RetryButton />
            </>
          )}
        </div>
      )}
    </>
  );
}

function RetryButton() {
  return (
    <Button
      size="sm"
      icon={<RotateCw className="size-3.5" />}
      onClick={() => void desktop.retryBackend()}
    >
      Reintentar
    </Button>
  );
}

function Failure({ detail }: { detail: string }) {
  return (
    <div className="max-w-md space-y-3">
      <h1 className="text-lg font-semibold">MILT no ha podido iniciarse</h1>
      <p role="alert" className="text-sm text-danger">
        {detail}
      </p>
      <p className="text-xs text-muted">
        El registro está en %APPDATA%\MILT\logs\backend.log.
      </p>
      <RetryButton />
    </div>
  );
}
