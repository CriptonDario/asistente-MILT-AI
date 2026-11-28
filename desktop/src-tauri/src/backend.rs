//! Supervisor del backend local (proceso auxiliar).
//!
//! - Lo lanza con tuberías privadas y le entrega un token de un solo uso por `stdin`.
//! - El backend elige el puerto y lo anuncia por `stdout` (nadie más puede suplantarlo).
//! - Si se cae, lo reinicia (con límite); si no puede arrancar, informa del motivo.
//! - Al salir cierra `stdin` para un apagado ordenado y, si no responde, lo mata.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

const START_TIMEOUT: Duration = Duration::from_secs(180);
const STOP_TIMEOUT: Duration = Duration::from_secs(8);
const RESTART_WINDOW: Duration = Duration::from_secs(300);
const MAX_RESTARTS: usize = 3;
const MAX_LINE_BYTES: u64 = 16 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum Status {
    Starting,
    Ready { port: u16 },
    Failed { detail: String },
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "event", rename_all = "lowercase")]
enum Event {
    Ready { port: u16 },
    Error { detail: String },
}

fn parse_event(line: &str) -> Option<Event> {
    serde_json::from_str(line.trim()).ok()
}

/// Cómo se lanza el backend.
#[derive(Clone, Debug)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// Permite además el origen del servidor de desarrollo de Vite.
    pub dev: bool,
}

type Listener = Arc<dyn Fn(&Status) + Send + Sync>;

struct Inner {
    status: Status,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    bootstrap_token: Option<String>,
    refresh_token: Option<String>,
    port_hint: u16,
    restarts: VecDeque<Instant>,
    stopping: bool,
    /// Hay un hilo supervisor en marcha (arrancando, vigilando o esperando a reiniciar).
    supervised: bool,
    generation: u64,
}

#[derive(Clone)]
pub struct Backend {
    inner: Arc<Mutex<Inner>>,
    launch: Launch,
    listener: Listener,
}

fn random_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("Sin fuente de azar segura: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

impl Backend {
    pub fn new(launch: Launch, listener: impl Fn(&Status) + Send + Sync + 'static) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                status: Status::Starting,
                child: None,
                stdin: None,
                bootstrap_token: None,
                refresh_token: None,
                port_hint: 0,
                restarts: VecDeque::new(),
                stopping: false,
                supervised: false,
                generation: 0,
            })),
            launch,
            listener: Arc::new(listener),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // Si otro hilo entró en pánico con el bloqueo, el estado sigue siendo utilizable.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn status(&self) -> Status {
        self.lock().status.clone()
    }

    /// Token de arranque: se entrega una sola vez.
    pub fn take_bootstrap_token(&self) -> Option<String> {
        self.lock().bootstrap_token.take()
    }

    /// El refresh token vive solo en la memoria de este proceso (nunca en disco), para
    /// que recargar la ventana no cierre la sesión.
    pub fn refresh_token(&self) -> Option<String> {
        self.lock().refresh_token.clone()
    }

    pub fn set_refresh_token(&self, token: Option<String>) {
        self.lock().refresh_token = token;
    }

    fn set_status(&self, status: Status) {
        self.lock().status = status.clone();
        (self.listener)(&status);
    }

    /// Arranca el supervisor (o lo vuelve a intentar tras un fallo definitivo).
    pub fn start(&self) {
        {
            let mut inner = self.lock();
            if inner.supervised || inner.stopping {
                return;
            }
            inner.supervised = true;
            inner.restarts.clear();
        }
        let this = self.clone();
        thread::spawn(move || this.supervise());
    }

    fn supervise(&self) {
        loop {
            self.set_status(Status::Starting);
            let outcome = self.run_once();
            let mut inner = self.lock();
            if inner.stopping {
                inner.supervised = false;
                return;
            }
            let failure = match outcome {
                // No llegó a arrancar: repetirlo daría el mismo error.
                Err(detail) => Some(detail),
                Ok(()) => {
                    let now = Instant::now();
                    while inner
                        .restarts
                        .front()
                        .is_some_and(|t| now.duration_since(*t) > RESTART_WINDOW)
                    {
                        inner.restarts.pop_front();
                    }
                    if inner.restarts.len() >= MAX_RESTARTS {
                        Some("El servidor local se cierra repetidamente.".to_string())
                    } else {
                        inner.restarts.push_back(now);
                        None
                    }
                }
            };
            if let Some(detail) = failure {
                inner.supervised = false;
                drop(inner);
                self.set_status(Status::Failed { detail });
                return;
            }
            drop(inner);
            thread::sleep(Duration::from_millis(800));
        }
    }

    fn spawn(&self) -> Result<(u64, impl Read), String> {
        let token = random_token()?;
        let mut command = Command::new(&self.launch.program);
        command
            .args(&self.launch.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // El entorno no debe cambiar la configuración del backend ni el intérprete.
        for (key, _) in std::env::vars_os() {
            let name = key.to_string_lossy().to_uppercase();
            let allowed = name == "MILT_DATA_DIR" || (self.launch.dev && name.starts_with("MILT_"));
            if (name.starts_with("MILT_") || name.starts_with("PYTHON")) && !allowed {
                command.env_remove(&key);
            }
        }
        if let Some(cwd) = &self.launch.cwd {
            command.current_dir(cwd);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }

        let mut inner = self.lock();
        if inner.stopping {
            return Err("La aplicación se está cerrando.".into());
        }
        if inner.port_hint != 0 {
            command.arg("--port-hint").arg(inner.port_hint.to_string());
        }
        let mut child = command.spawn().map_err(|e| {
            format!("No se pudo iniciar {}: {e}", self.launch.program.display())
        })?;
        let mut stdin = child.stdin.take().ok_or("Sin tubería de entrada.")?;
        let stdout = child.stdout.take().ok_or("Sin tubería de salida.")?;
        let hello = serde_json::json!({ "token": token, "dev": self.launch.dev });
        // Si falla (el proceso ya murió), se detectará al leer su salida.
        let _ = writeln!(stdin, "{hello}");
        let _ = stdin.flush();
        inner.generation += 1;
        inner.bootstrap_token = Some(token);
        inner.stdin = Some(stdin);
        inner.child = Some(child);
        Ok((inner.generation, stdout))
    }

    /// Una vida del proceso. `Ok` si llegó a estar listo (y luego terminó).
    fn run_once(&self) -> Result<(), String> {
        let (generation, stdout) = self.spawn()?;
        self.watch_start(generation);

        let mut ready = false;
        let mut error: Option<String> = None;
        let mut reader = BufReader::new(stdout);
        loop {
            let mut line = Vec::new();
            match (&mut reader).take(MAX_LINE_BYTES).read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            match parse_event(&String::from_utf8_lossy(&line)) {
                Some(Event::Ready { port }) if port != 0 => {
                    ready = true;
                    self.lock().port_hint = port;
                    self.set_status(Status::Ready { port });
                }
                Some(Event::Error { detail }) => error = Some(detail),
                _ => {}
            }
        }
        let code = self.reap();
        if ready {
            return Ok(());
        }
        Err(error.unwrap_or_else(|| match code {
            Some(code) => format!("El servidor local terminó al arrancar (código {code})."),
            None => "El servidor local no respondió a tiempo.".to_string(),
        }))
    }

    /// Mata el proceso si no está listo a tiempo.
    fn watch_start(&self, generation: u64) {
        let this = self.clone();
        thread::spawn(move || {
            let deadline = Instant::now() + START_TIMEOUT;
            while Instant::now() < deadline {
                thread::sleep(Duration::from_secs(1));
                let inner = this.lock();
                if inner.generation != generation || inner.status != Status::Starting {
                    return;
                }
            }
            if let Some(child) = this.lock().child.as_mut() {
                let _ = child.kill();
            }
        });
    }

    /// Espera a que el proceso termine (su salida ya se cerró) y limpia el estado.
    fn reap(&self) -> Option<i32> {
        let deadline = Instant::now() + STOP_TIMEOUT;
        loop {
            let mut inner = self.lock();
            let Some(child) = inner.child.as_mut() else {
                return None;
            };
            match child.try_wait() {
                Ok(None) if Instant::now() < deadline => {}
                Ok(Some(exit)) => {
                    inner.child = None;
                    inner.stdin = None;
                    inner.bootstrap_token = None;
                    return exit.code();
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    inner.child = None;
                    inner.stdin = None;
                    inner.bootstrap_token = None;
                    return None;
                }
            }
            drop(inner);
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Apagado ordenado (bloqueante, con límite de tiempo).
    pub fn stop(&self) {
        {
            let mut inner = self.lock();
            inner.stopping = true;
            inner.refresh_token = None;
            inner.stdin = None; // cerrar la tubería pide al backend que se apague
        }
        self.reap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn python() -> Option<PathBuf> {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../backend/.venv/Scripts/python.exe");
        path.exists().then_some(path)
    }

    fn backend(code: &str) -> Option<(Backend, mpsc::Receiver<Status>)> {
        let launch = Launch {
            program: python()?,
            args: vec!["-c".into(), code.into()],
            cwd: None,
            dev: false,
        };
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let backend = Backend::new(launch, move |s| {
            let _ = tx.lock().unwrap().send(s.clone());
        });
        Some((backend, rx))
    }

    fn wait_for(rx: &mpsc::Receiver<Status>, matches: impl Fn(&Status) -> bool) -> Status {
        loop {
            let status = rx
                .recv_timeout(Duration::from_secs(30))
                .expect("no llegó el estado esperado");
            if matches(&status) {
                return status;
            }
        }
    }

    const WELL_BEHAVED: &str = "import sys,json\n\
        hello=json.loads(sys.stdin.readline())\n\
        assert len(hello['token'])==64 and hello['dev'] is False\n\
        print('ruido que no es json',flush=True)\n\
        print(json.dumps({'event':'ready','port':50001}),flush=True)\n\
        sys.stdin.read()\n";

    #[test]
    fn parses_only_protocol_events() {
        assert_eq!(
            parse_event("{\"event\":\"ready\",\"port\":123}\n"),
            Some(Event::Ready { port: 123 })
        );
        assert_eq!(
            parse_event(r#"{"event":"error","detail":"x"}"#),
            Some(Event::Error { detail: "x".into() })
        );
        for bad in ["", "hola", "{}", r#"{"event":"ready"}"#, r#"{"event":"ready","port":99999}"#] {
            assert_eq!(parse_event(bad), None, "{bad}");
        }
    }

    #[test]
    fn status_json_matches_the_frontend_contract() {
        let json = |s: &Status| serde_json::to_string(s).unwrap();
        assert_eq!(json(&Status::Starting), r#"{"status":"starting"}"#);
        assert_eq!(json(&Status::Ready { port: 7 }), r#"{"status":"ready","port":7}"#);
        assert_eq!(
            json(&Status::Failed { detail: "x".into() }),
            r#"{"status":"failed","detail":"x"}"#
        );
    }

    #[test]
    fn tokens_are_random_and_long() {
        let (a, b) = (random_token().unwrap(), random_token().unwrap());
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
    }

    #[test]
    fn ready_then_single_use_token_then_clean_stop() {
        let Some((backend, rx)) = backend(WELL_BEHAVED) else { return };
        backend.start();
        assert_eq!(
            wait_for(&rx, |s| matches!(s, Status::Ready { .. })),
            Status::Ready { port: 50001 }
        );
        assert_eq!(backend.take_bootstrap_token().unwrap().len(), 64);
        assert!(backend.take_bootstrap_token().is_none());
        backend.set_refresh_token(Some("r".into()));
        assert_eq!(backend.refresh_token().as_deref(), Some("r"));
        let started = Instant::now();
        backend.stop();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(backend.refresh_token().is_none());
        backend.start(); // tras parar no vuelve a arrancar
        assert!(backend.lock().child.is_none());
    }

    #[test]
    fn startup_error_is_reported_without_retrying() {
        let code = "import json,sys\nsys.stdin.readline()\n\
            print(json.dumps({'event':'error','detail':'Otra instancia'}),flush=True)\nsys.exit(2)";
        let Some((backend, rx)) = backend(code) else { return };
        backend.start();
        assert_eq!(
            wait_for(&rx, |s| matches!(s, Status::Failed { .. })),
            Status::Failed { detail: "Otra instancia".into() }
        );
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_err());
    }

    #[test]
    fn crashes_restart_a_limited_number_of_times() {
        let code = "import json,sys\nsys.stdin.readline()\n\
            print(json.dumps({'event':'ready','port':50002}),flush=True)\nsys.exit(1)";
        let Some((backend, rx)) = backend(code) else { return };
        backend.start();
        let ready = std::cell::Cell::new(0);
        let last = wait_for(&rx, |s| {
            if matches!(s, Status::Ready { .. }) {
                ready.set(ready.get() + 1);
            }
            matches!(s, Status::Failed { .. })
        });
        assert_eq!(ready.get(), 1 + MAX_RESTARTS);
        assert!(matches!(last, Status::Failed { detail } if detail.contains("repetidamente")));
        assert_eq!(backend.lock().restarts.len(), MAX_RESTARTS);
    }

    #[test]
    fn missing_program_fails_cleanly() {
        let launch = Launch {
            program: PathBuf::from("no-existe-milt.exe"),
            args: vec![],
            cwd: None,
            dev: false,
        };
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let backend = Backend::new(launch, move |s| {
            let _ = tx.lock().unwrap().send(s.clone());
        });
        backend.start();
        assert!(matches!(
            wait_for(&rx, |s| matches!(s, Status::Failed { .. })),
            Status::Failed { detail } if detail.contains("No se pudo iniciar")
        ));
    }

    #[test]
    fn a_hung_backend_is_killed_on_stop() {
        let code = "import json,sys,time\nsys.stdin.readline()\n\
            print(json.dumps({'event':'ready','port':50003}),flush=True)\ntime.sleep(600)";
        let Some((backend, rx)) = backend(code) else { return };
        backend.start();
        wait_for(&rx, |s| matches!(s, Status::Ready { .. }));
        let started = Instant::now();
        backend.stop();
        assert!(started.elapsed() < STOP_TIMEOUT + Duration::from_secs(4));
        assert!(backend.lock().child.is_none());
    }
}
