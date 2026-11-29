//! Supervisor del backend local (proceso auxiliar) y sesión de la app de escritorio.
//!
//! - Lo lanza con tuberías privadas y le entrega un token de un solo uso por `stdin`.
//! - El backend elige el puerto y lo anuncia por `stdout` (nadie más puede suplantarlo).
//! - Si se cae, lo reinicia (con límite); si no puede arrancar, informa del motivo.
//! - Al salir cierra `stdin` para un apagado ordenado y, si no responde, lo mata. En
//!   Windows va dentro de un *Job Object*: sus procesos hijos mueren con él.
//! - La sesión (token de arranque y refresh token) se gestiona aquí: la interfaz nunca ve
//!   esos tokens y una recarga de la ventana no puede perder una rotación a medias.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const START_TIMEOUT: Duration = Duration::from_secs(180);
/// Mayor que el cierre ordenado del backend (5 s de conexiones + limpieza).
const STOP_TIMEOUT: Duration = Duration::from_secs(20);
const RESTART_WINDOW: Duration = Duration::from_secs(300);
const MAX_RESTARTS: usize = 3;
const MAX_LINE_BYTES: u64 = 16 * 1024;
const MAX_HTTP_BYTES: u64 = 1024 * 1024;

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

/// Respuesta de la API tal cual (código y cuerpo), sin los tokens de sesión.
#[derive(Debug, Serialize)]
pub struct Reply {
    pub status: u16,
    pub body: Value,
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
    /// Se puede entrar con el token de arranque (como el primer administrador). Deja de
    /// valer al cerrar sesión o al entrar con contraseña: después de eso, nunca se vuelve
    /// a entrar sin contraseña en esta ejecución (ni siquiera tras reiniciar el backend).
    allow_bootstrap: bool,
    port_hint: u16,
    restarts: VecDeque<Instant>,
    stopping: bool,
    /// Hay un hilo supervisor en marcha (arrancando, vigilando o esperando a reiniciar).
    supervised: bool,
    generation: u64,
    /// Generación que se mató por no arrancar a tiempo.
    timed_out: Option<u64>,
}

#[derive(Clone)]
pub struct Backend {
    inner: Arc<Mutex<Inner>>,
    /// Serializa las operaciones de sesión (una rotación de refresh token a la vez).
    session: Arc<Mutex<()>>,
    job: Arc<job::Job>,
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
                allow_bootstrap: true,
                port_hint: 0,
                restarts: VecDeque::new(),
                stopping: false,
                supervised: false,
                generation: 0,
                timed_out: None,
            })),
            session: Arc::new(Mutex::new(())),
            job: Arc::new(job::Job::new()),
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
                // Estado y fin de la supervisión en el mismo bloqueo: un «Reintentar»
                // inmediato no puede quedar tapado por este «Failed».
                let status = Status::Failed { detail };
                inner.status = status.clone();
                inner.supervised = false;
                drop(inner);
                (self.listener)(&status);
                return;
            }
            drop(inner);
            thread::sleep(Duration::from_millis(800));
        }
    }

    fn command(&self, port_hint: u16) -> Command {
        let mut command = Command::new(&self.launch.program);
        command
            .args(&self.launch.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if port_hint != 0 {
            command.arg("--port-hint").arg(port_hint.to_string());
        }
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
        command
    }

    fn spawn(&self) -> Result<(u64, impl Read), String> {
        let token = random_token()?;
        let port_hint = {
            let inner = self.lock();
            if inner.stopping {
                return Err("La aplicación se está cerrando.".into());
            }
            inner.port_hint
        };
        // Fuera del bloqueo: crear el proceso puede tardar (p. ej. el antivirus analiza el
        // ejecutable) y la interfaz no debe quedarse congelada esperando.
        let mut child = self.command(port_hint).spawn().map_err(|e| {
            format!("No se pudo iniciar {}: {e}", self.launch.program.display())
        })?;
        // Antes de enviarle el saludo: hasta entonces el backend no lanza ningún hijo.
        self.job.assign(&child);
        let mut stdin = child.stdin.take().ok_or("Sin tubería de entrada.")?;
        let stdout = child.stdout.take().ok_or("Sin tubería de salida.")?;
        let hello = json!({ "token": token, "dev": self.launch.dev });
        // Si falla (el proceso ya murió), se detectará al leer su salida.
        let _ = writeln!(stdin, "{hello}");
        let _ = stdin.flush();

        let mut inner = self.lock();
        if inner.stopping {
            drop(inner);
            let _ = child.kill();
            let _ = child.wait();
            return Err("La aplicación se está cerrando.".into());
        }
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
        if self.lock().timed_out == Some(generation) {
            return Err("El servidor local no respondió a tiempo.".into());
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
            let mut inner = this.lock();
            if inner.generation == generation {
                inner.timed_out = Some(generation);
                if let Some(child) = inner.child.as_mut() {
                    let _ = child.kill();
                }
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
                    // Se saca del estado y se mata fuera del bloqueo.
                    let mut child = inner.child.take()?;
                    inner.stdin = None;
                    inner.bootstrap_token = None;
                    drop(inner);
                    let _ = child.kill();
                    let _ = child.wait();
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
        // Lo que quede (p. ej. un proceso de lectura de documentos) muere con el Job.
        self.job.close();
    }

    // -------------------------------------------------------------- sesión
    fn port(&self) -> Result<u16, String> {
        match self.lock().status {
            Status::Ready { port } => Ok(port),
            _ => Err("El servidor local no está listo.".into()),
        }
    }

    /// Renueva la sesión: con el refresh token guardado o, si no hay (o lo rechaza) y aún
    /// está permitido, canjeando el token de arranque. La rotación ocurre aquí entera, así
    /// que recargar la ventana a mitad no deja un token ya revocado.
    pub fn refresh_session(&self) -> Result<Reply, String> {
        let _session = self.session.lock().unwrap_or_else(|e| e.into_inner());
        let port = self.port()?;
        let refresh = self.lock().refresh_token.clone();
        if let Some(token) = refresh {
            let (status, body) =
                http_post(port, "/api/v1/auth/refresh", &json!({ "refresh_token": token }), &[])?;
            if status == 200 {
                return Ok(self.keep_session(body));
            }
            if status != 401 && status != 403 && status != 409 {
                return Ok(Reply { status, body }); // p. ej. 5xx: no se toca la sesión
            }
            let mut inner = self.lock();
            if inner.refresh_token.as_deref() == Some(token.as_str()) {
                inner.refresh_token = None;
            }
            if !inner.allow_bootstrap {
                return Ok(Reply { status, body });
            }
        }
        let bootstrap = {
            let inner = self.lock();
            if inner.allow_bootstrap { inner.bootstrap_token.clone() } else { None }
        };
        let Some(token) = bootstrap else {
            return Ok(Reply { status: 401, body: json!({ "code": "no_session" }) });
        };
        let (status, body) =
            http_post(port, "/api/v1/auth/local-exchange", &json!({ "token": token }), &[])?;
        if status == 200 {
            self.lock().bootstrap_token = None;
            return Ok(self.keep_session(body));
        }
        // 409: todavía no hay administrador; el token sigue sirviendo después.
        Ok(Reply { status, body })
    }

    fn keep_session(&self, mut body: Value) -> Reply {
        if let Some(token) = body.get("refresh_token").and_then(Value::as_str) {
            if token.len() <= 512 {
                self.lock().refresh_token = Some(token.to_string());
            }
        }
        if let Some(map) = body.as_object_mut() {
            map.remove("refresh_token");
        }
        Reply { status: 200, body }
    }

    /// Inicio de sesión con contraseña: a partir de aquí no se entra sin ella.
    pub fn accept_login(&self, refresh_token: String) -> Result<(), String> {
        if refresh_token.len() > 512 {
            return Err("Token demasiado largo.".into());
        }
        let _session = self.session.lock().unwrap_or_else(|e| e.into_inner());
        let mut inner = self.lock();
        inner.refresh_token = Some(refresh_token);
        inner.allow_bootstrap = false;
        Ok(())
    }

    pub fn sign_out(&self) {
        let _session = self.session.lock().unwrap_or_else(|e| e.into_inner());
        let mut inner = self.lock();
        inner.refresh_token = None;
        inner.allow_bootstrap = false;
    }

    /// Crea el primer administrador: el backend lo exige con el token de arranque, para que
    /// ningún otro proceso local pueda adueñarse de una instalación recién hecha.
    pub fn register_admin(&self, body: Value) -> Result<Reply, String> {
        let port = self.port()?;
        let token = self.lock().bootstrap_token.clone().unwrap_or_default();
        let (status, body) =
            http_post(port, "/api/v1/auth/register", &body, &[("X-MILT-Bootstrap", &token)])?;
        Ok(Reply { status, body })
    }
}

// ------------------------------------------------------------------ HTTP local mínimo
/// POST JSON a 127.0.0.1 (HTTP/1.1, una petición por conexión). Error = sin conexión.
fn http_post(
    port: u16,
    path: &str,
    body: &Value,
    headers: &[(&str, &str)],
) -> Result<(u16, Value), String> {
    let offline = |e: std::io::Error| format!("Sin conexión con el servidor local: {e}");
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(5)).map_err(offline)?;
    stream.set_read_timeout(Some(Duration::from_secs(60))).map_err(offline)?;
    let payload = body.to_string();
    let mut request = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
         Accept: application/json\r\nConnection: close\r\nContent-Length: {}\r\n",
        payload.len()
    );
    for (name, value) in headers {
        if value.contains(['\r', '\n']) {
            return Err("Cabecera no válida.".into());
        }
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(&payload);
    stream.write_all(request.as_bytes()).map_err(offline)?;
    let mut raw = Vec::new();
    stream.take(MAX_HTTP_BYTES).read_to_end(&mut raw).map_err(offline)?;
    parse_response(&raw)
}

fn parse_response(raw: &[u8]) -> Result<(u16, Value), String> {
    let invalid = || "Respuesta no válida del servidor local.".to_string();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or_else(invalid)?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(invalid)?;
    let chunked = head
        .lines()
        .any(|l| l.to_ascii_lowercase().replace(' ', "") == "transfer-encoding:chunked");
    let mut body = raw[split + 4..].to_vec();
    if chunked {
        body = dechunk(&body).ok_or_else(invalid)?;
    }
    let value = if body.iter().all(u8::is_ascii_whitespace) {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap_or(Value::Null)
    };
    Ok((status, value))
}

fn dechunk(mut data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let end = data.windows(2).position(|w| w == b"\r\n")?;
        let size_text = std::str::from_utf8(&data[..end]).ok()?;
        let size = usize::from_str_radix(size_text.split(';').next()?.trim(), 16).ok()?;
        data = &data[end + 2..];
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(data.get(..size)?);
        data = data.get(size + 2..)?;
    }
}

// ------------------------------------------------------------------ Job Object
#[cfg(windows)]
mod job {
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use std::sync::Mutex;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    struct Handle(HANDLE);
    // Un manejador de Windows se puede usar desde cualquier hilo.
    unsafe impl Send for Handle {}

    /// Al cerrar el Job (o si la app muere), Windows termina todos sus procesos.
    pub struct Job(Mutex<Option<Handle>>);

    impl Job {
        pub fn new() -> Self {
            // SAFETY: llamadas FFI con punteros válidos (estructura local inicializada).
            let handle = unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    None
                } else {
                    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                    let ok = SetInformationJobObject(
                        job,
                        JobObjectExtendedLimitInformation,
                        (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                        std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                    );
                    if ok == 0 {
                        CloseHandle(job);
                        None
                    } else {
                        Some(Handle(job))
                    }
                }
            };
            Self(Mutex::new(handle))
        }

        pub fn assign(&self, child: &Child) {
            if let Some(job) = self.0.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                // SAFETY: ambos manejadores son válidos mientras dura la llamada.
                unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle()) };
            }
        }

        pub fn close(&self) {
            if let Some(job) = self.0.lock().unwrap_or_else(|e| e.into_inner()).take() {
                // SAFETY: el manejador es nuestro y se cierra una sola vez.
                unsafe { CloseHandle(job.0) };
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            self.close();
        }
    }
}

#[cfg(not(windows))]
mod job {
    use std::process::Child;

    pub struct Job;

    impl Job {
        pub fn new() -> Self {
            Self
        }
        pub fn assign(&self, _child: &Child) {}
        pub fn close(&self) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc;

    fn python() -> Option<PathBuf> {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../backend/.venv/Scripts/python.exe");
        path.exists().then_some(path)
    }

    fn with_program(program: PathBuf, args: Vec<String>) -> (Backend, mpsc::Receiver<Status>) {
        let launch = Launch { program, args, cwd: None, dev: false };
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let backend = Backend::new(launch, move |s| {
            let _ = tx.lock().unwrap().send(s.clone());
        });
        (backend, rx)
    }

    fn backend(code: &str) -> Option<(Backend, mpsc::Receiver<Status>)> {
        Some(with_program(python()?, vec!["-c".into(), code.into()]))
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
    fn http_responses_are_parsed() {
        let plain = b"HTTP/1.1 409 Conflict\r\ncontent-length: 13\r\n\r\n{\"code\":\"x\"}";
        assert_eq!(parse_response(plain).unwrap(), (409, json!({"code": "x"})));
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n{\"a\":\r\n2\r\n1}\r\n0\r\n\r\n";
        assert_eq!(parse_response(chunked).unwrap(), (200, json!({"a": 1})));
        assert_eq!(parse_response(b"HTTP/1.1 204 No Content\r\n\r\n").unwrap(), (204, Value::Null));
        assert!(parse_response(b"basura").is_err());
    }

    #[test]
    fn ready_then_clean_stop() {
        let Some((backend, rx)) = backend(WELL_BEHAVED) else { return };
        backend.start();
        assert_eq!(
            wait_for(&rx, |s| matches!(s, Status::Ready { .. })),
            Status::Ready { port: 50001 }
        );
        assert_eq!(backend.lock().bootstrap_token.as_ref().map(String::len), Some(64));
        backend.accept_login("r".into()).unwrap();
        let started = Instant::now();
        backend.stop();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(backend.lock().refresh_token.is_none());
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
        assert_eq!(backend.status(), Status::Failed { detail: "Otra instancia".into() });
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
        let (backend, rx) = with_program(PathBuf::from("no-existe-milt.exe"), vec![]);
        backend.start();
        assert!(matches!(
            wait_for(&rx, |s| matches!(s, Status::Failed { .. })),
            Status::Failed { detail } if detail.contains("No se pudo iniciar")
        ));
    }

    #[test]
    fn a_hung_backend_is_killed_on_stop_with_its_children() {
        // El «backend» lanza un hijo que dejaría un archivo si sobreviviera.
        let dir = std::env::temp_dir().join(format!("milt-job-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("hijo-vivo.txt");
        let _ = std::fs::remove_file(&marker);
        let child = dir.join("hijo.py");
        std::fs::write(
            &child,
            format!(
                "import time, pathlib\ntime.sleep(28)\npathlib.Path(r'{}').write_text('x')\n",
                marker.display()
            ),
        )
        .unwrap();
        let code = format!(
            "import json, sys, time, subprocess\n\
             sys.stdin.readline()\n\
             subprocess.Popen([sys.executable, r'{}'])\n\
             print(json.dumps({{'event': 'ready', 'port': 50003}}), flush=True)\n\
             sys.stdin.close()\n\
             time.sleep(600)\n",
            child.display()
        );
        // El intérprete real: el de .venv es un lanzador que crea otro proceso antes de
        // poder asignarlo al Job (el backend congelado es un único proceso).
        let Some(venv) = python() else { return };
        let base = Command::new(venv)
            .args(["-c", "import sys; print(sys._base_executable)"])
            .output()
            .unwrap();
        let base = PathBuf::from(String::from_utf8_lossy(&base.stdout).trim());
        let (backend, rx) = with_program(base, vec!["-c".into(), code]);
        backend.start();
        wait_for(&rx, |s| matches!(s, Status::Ready { .. }));
        let started = Instant::now();
        backend.stop();
        assert!(started.elapsed() < STOP_TIMEOUT + Duration::from_secs(4));
        assert!(backend.lock().child.is_none());
        // El hijo escribiría a los 28 s; el cierre tarda como mucho STOP_TIMEOUT (20 s).
        thread::sleep(Duration::from_secs(12));
        assert!(!marker.exists(), "el proceso hijo murió con el Job");
    }

    // ------------------------------------------------------------ sesión
    /// Servidor HTTP falso: responde según la ruta y anota lo que recibe.
    fn fake_api(
        replies: Vec<(&'static str, u16, Value)>,
    ) -> (u16, Arc<Mutex<Vec<(String, String)>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        thread::spawn(move || {
            let mut replies = VecDeque::from(replies);
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut buf = vec![0u8; 8192];
                let n = stream.read(&mut buf).unwrap();
                let text = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = text.split(' ').nth(1).unwrap_or("").to_string();
                log.lock().unwrap().push((path.clone(), text));
                let (expected, status, body) = replies.pop_front().unwrap();
                assert_eq!(path, expected);
                let body = body.to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\ncontent-length: {}\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (port, seen)
    }

    fn ready_backend(port: u16) -> Backend {
        let (backend, _rx) = with_program(PathBuf::from("x"), vec![]);
        {
            let mut inner = backend.lock();
            inner.status = Status::Ready { port };
            inner.bootstrap_token = Some("arranque".into());
        }
        backend
    }

    fn tokens(refresh: &str) -> Value {
        json!({ "access_token": "a", "refresh_token": refresh, "user": {} })
    }

    #[test]
    fn first_session_uses_the_bootstrap_token_once_and_hides_tokens() {
        let (port, seen) = fake_api(vec![
            ("/api/v1/auth/local-exchange", 200, tokens("r1")),
            ("/api/v1/auth/refresh", 200, tokens("r2")),
        ]);
        let backend = ready_backend(port);
        let reply = backend.refresh_session().unwrap();
        assert_eq!(reply.status, 200);
        assert!(reply.body.get("refresh_token").is_none(), "la interfaz no ve el refresh");
        assert_eq!(reply.body["access_token"], "a");
        assert!(backend.lock().bootstrap_token.is_none());
        backend.refresh_session().unwrap();
        let seen = seen.lock().unwrap();
        assert!(seen[0].1.contains("\"token\":\"arranque\""));
        assert!(seen[1].1.contains("\"refresh_token\":\"r1\""));
        assert_eq!(backend.lock().refresh_token.as_deref(), Some("r2"));
    }

    #[test]
    fn no_admin_yet_keeps_the_bootstrap_token_for_registration() {
        let (port, seen) = fake_api(vec![
            ("/api/v1/auth/local-exchange", 409, json!({})),
            ("/api/v1/auth/register", 201, json!({"id": "u"})),
            ("/api/v1/auth/local-exchange", 200, tokens("r1")),
        ]);
        let backend = ready_backend(port);
        assert_eq!(backend.refresh_session().unwrap().status, 409);
        let reply = backend.register_admin(json!({"email": "a@b.c"})).unwrap();
        assert_eq!(reply.status, 201);
        assert!(seen.lock().unwrap()[1].1.contains("X-MILT-Bootstrap: arranque\r\n"));
        assert_eq!(backend.refresh_session().unwrap().status, 200);
    }

    #[test]
    fn after_logout_or_password_login_the_bootstrap_token_is_never_used() {
        let (port, seen) = fake_api(vec![("/api/v1/auth/refresh", 401, json!({}))]);
        let backend = ready_backend(port);
        backend.sign_out();
        assert_eq!(backend.refresh_session().unwrap().status, 401);
        assert!(seen.lock().unwrap().is_empty(), "ni siquiera se intenta el canje");
        backend.accept_login("r1".into()).unwrap();
        assert_eq!(backend.refresh_session().unwrap().status, 401);
        assert!(backend.lock().refresh_token.is_none());
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_rejected_refresh_recovers_with_a_new_bootstrap_token_if_allowed() {
        // P. ej. el backend murió justo después de rotar: el token guardado ya no vale.
        let (port, _seen) = fake_api(vec![
            ("/api/v1/auth/refresh", 409, json!({})),
            ("/api/v1/auth/local-exchange", 200, tokens("r9")),
        ]);
        let backend = ready_backend(port);
        backend.lock().refresh_token = Some("viejo".into());
        assert_eq!(backend.refresh_session().unwrap().status, 200);
        assert_eq!(backend.lock().refresh_token.as_deref(), Some("r9"));
    }

    #[test]
    fn server_errors_and_offline_keep_the_session() {
        let (port, _seen) = fake_api(vec![("/api/v1/auth/refresh", 503, json!({}))]);
        let backend = ready_backend(port);
        backend.lock().refresh_token = Some("r1".into());
        assert_eq!(backend.refresh_session().unwrap().status, 503);
        assert_eq!(backend.lock().refresh_token.as_deref(), Some("r1"));
        let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        backend.lock().status = Status::Ready { port: closed };
        assert!(backend.refresh_session().is_err());
        assert_eq!(backend.lock().refresh_token.as_deref(), Some("r1"));
        backend.lock().status = Status::Starting;
        assert!(backend.refresh_session().is_err());
    }
}
