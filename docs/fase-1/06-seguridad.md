# 06 — Estrategia de seguridad

## 1. Modelo de amenazas (resumen)

| Activo | Amenaza | Mitigación principal |
|--------|---------|----------------------|
| Archivos y equipo local | El modelo, manipulado por **inyección de prompt** desde un documento o una web, intenta leer, escribir o ejecutar algo | Herramientas con permisos, `fs_guard`, confirmación humana, salidas de herramientas tratadas como datos |
| Backend local en `127.0.0.1` | Otra web abierta en el navegador ataca `localhost` (CSRF o DNS rebinding) | Validación de la cabecera `Host`, CORS estricto, token local obligatorio y sin cookies en el perfil local |
| Cuentas web | Fuerza bruta, *credential stuffing*, robo de token | Argon2id, rate limit, bloqueo progresivo, access token de 15 min y refresh rotativo con detección de reutilización |
| Datos de un usuario | Acceso de otro usuario (IDOR) | Filtro `user_id` obligatorio en los repositorios y en el `VectorStore`, con pruebas de autorización por endpoint |
| Archivos subidos | Archivos maliciosos, *zip bombs*, *path traversal* | Límite de tamaño, MIME real, nombre UUID, parsers sin macros, límites de páginas y celdas |
| Secretos | Fuga por logs o repositorio | `.env` fuera de Git, keyring del SO, redacción en logs, `detect-secrets` en *pre-commit* |
| Sincronización | Lectura en el servidor | TLS 1.3 + cifrado E2E opcional |

## 2. Autenticación

- **Contraseñas:** Argon2id (`argon2-cffi`, `PasswordHasher` con parámetros ajustados para unos 50–100 ms en el servidor: `time_cost=3`, `memory_cost=64 MiB`, `parallelism=2`, ajustables en `.env`). `check_needs_rehash` actualiza los hashes antiguos al iniciar sesión.
- Política: mínimo 12 caracteres, comprobación contra una lista local de contraseñas comunes y sin reglas de composición arbitrarias (NIST SP 800-63B).
- **Tokens:**
  - *Access* JWT de 15 min con `sub`, `role`, `sid`, `exp`, `iat`, `jti`, `aud`, `iss`. Algoritmo fijado en la verificación (sin aceptar `alg: none`).
  - *Refresh* opaco (256 bits aleatorios) de 30 días, guardado como **hash SHA-256**, rotado en cada uso. Si se reutiliza uno ya rotado, se revoca toda su familia.
  - En web: refresh en cookie `HttpOnly; Secure; SameSite=Strict; Path=/api/v1/auth`. El access token se mantiene **solo en memoria** en el frontend, nunca en `localStorage`.
- **CSRF del refresh por cookie:** `/auth/refresh` con cookie exige la cabecera `X-MILT-Client: web`. Una cabecera propia obliga al navegador a hacer *preflight* CORS, que falla para cualquier origen no autorizado. Es necesario porque, para `SameSite`, otras webs en `localhost:<otro puerto>` cuentan como el mismo sitio.
- **Rotación atómica:** el refresh se consume con un `UPDATE … WHERE revoked_at IS NULL` (solo gana una petición concurrente). Una reutilización dentro de los 10 s siguientes, con la sesión todavía viva, devuelve 409 en lugar de revocar la sesión.
- **Contador de fallos atómico** (`failed_logins = failed_logins + 1`) y el **cambio de contraseña** también tiene límite de intentos y cuenta para el bloqueo.
- **Perfil local (Tauri):** en cada arranque, Tauri genera un **token aleatorio de un solo uso** (256 bits) y lo pasa al backend por **`stdin`** (no por variable de entorno, que otros procesos del usuario pueden leer). El backend abre él mismo un puerto libre en `127.0.0.1` en modo exclusivo y lo anuncia por su `stdout`, así que ningún otro proceso puede suplantarlo para recibir el token. El WebView obtiene el token por IPC, una sola vez, y lo canjea en `/auth/local-exchange`.
- **Sesión de escritorio:** sin cookies. El proceso nativo hace él mismo la renovación y guarda el refresh token en memoria, nunca en disco. La página solo recibe el access token (15 min), y ni el token de arranque ni el refresh llegan a ella. Así una recarga de la ventana a mitad de una rotación no deja la sesión con un token ya revocado. Cada arranque abre una sesión nueva y revoca todas las anteriores del dispositivo «MILT Escritorio».
- **Entrada sin contraseña, con límites:** solo mientras la sesión venga del token de arranque. Tras cerrar sesión o entrar con contraseña, la app no vuelve a entrar sin contraseña en esa ejecución, aunque el backend se reinicie. **Consecuencia:** quien pueda abrir MILT con tu usuario de Windows entra sin contraseña como el primer administrador; la protección es tu sesión de Windows.
- **Instalación sin dueño:** con el backend de escritorio, el primer administrador solo se puede crear presentando el token de arranque (cabecera `X-MILT-Bootstrap`, que añade el proceso nativo). Así ningún otro proceso local, ni otra app Tauri (que comparte el origen `http://tauri.localhost`), puede adueñarse de una instalación recién hecha.
- **Procesos:** el backend va dentro de un *Job Object* con `KILL_ON_JOB_CLOSE`. Si la app se cierra o falla, mueren también los procesos de lectura de documentos.
- En modo local de desarrollo (sin Tauri) se exige un login normal.
- **Fuerza bruta:** rate limit por IP y por cuenta (5 intentos/min) y bloqueo progresivo (`locked_until`). Mensajes de error genéricos para no revelar qué cuentas existen.
- **2FA (TOTP):** previsto en Fase 7 para el perfil servidor y el acceso remoto.

## 3. Autorización (RBAC + propiedad)

- Roles: `admin` y `user`. Los permisos se definen en código (`rbac.py`), por ejemplo `users:manage`, `models:pull`, `scripts:register`, `audit:read_all`.
- Dependencia `require_permission("...")` en cada endpoint, más una **comprobación de propiedad** en el repositorio: todas las consultas incluyen `user_id = current_user.id`. Si el recurso es de otro usuario se devuelve 404, no 403, para no confirmar que existe.
- Pruebas automáticas: un test parametrizado recorre **todas** las rutas del OpenAPI y verifica que sin token devuelven 401 (salvo la lista explícita de rutas públicas).

## 4. Seguridad de herramientas y ejecución (núcleo crítico)

**Principio: el LLM propone, la política decide y el usuario confirma.**

| Nivel de riesgo | Ejemplos | Política por defecto (local) | Sesión remota |
|-----------------|----------|-------------------------------|---------------|
| `read` | `file.read`, `project.tree`, `doc.search`, `logs.analyze` | Automática, **dentro de las raíces permitidas** | Automática |
| `write` | Crear o modificar archivos, guardar reportes | **Confirmar** | Denegada |
| `execute` | `script.run`, flujos con scripts | **Confirmar siempre** (no se puede cambiar a automática) | Denegada |
| `network` | `net.diagnose` (red propia) | Confirmar | Denegada |

Controles:

1. **Sin comandos arbitrarios.** No existe ninguna herramienta "shell". `script.run` solo ejecuta scripts **registrados** por un admin en local, identificados por ruta absoluta + **hash SHA-256** (si el archivo cambia, se bloquea) y con argumentos validados contra un esquema.
2. **Ejecución:** `subprocess` con lista de argumentos (`shell=False`), entorno mínimo (sin variables con secretos), directorio de trabajo controlado, `timeout` (30 s por defecto), límite de salida (1 MB) y terminación del árbol de procesos. En Windows se usa un **Job Object** con límite de memoria y `KILL_ON_JOB_CLOSE`. Como opción, se puede ejecutar dentro de un contenedor Docker desechable sin red.
3. **`fs_guard`:** las rutas se resuelven con `Path.resolve(strict=True)` y deben quedar dentro de `allowed_roots`. Se rechazan los symlinks y *junctions* que salgan de la raíz, y en Windows también los *Alternate Data Streams* (`:`) y las rutas UNC. Lista de denegación fija: `.ssh`, `.env`, almacenes de credenciales del navegador, `C:\Windows\System32\config`, etc.
4. **Validación de argumentos** con Pydantic (`extra="forbid"`) antes de ejecutar. Si es inválido, se devuelve un error al modelo y no se ejecuta nada.
5. **Confirmación:** la interfaz muestra la herramienta, los argumentos **reales** (no el resumen del modelo) y el nivel de riesgo. Expira en 120 s (= denegada).
6. **Límites del agente:** máximo 8 llamadas a herramientas por turno y presupuesto de tiempo total.
7. **Defensa ante inyección de prompt:** el contenido de documentos y de resultados de herramientas se envuelve como *datos no confiables* y el prompt de sistema indica no obedecer instrucciones que vengan de ahí. Además, ninguna acción sensible se ejecuta sin confirmación, **aunque el modelo sea engañado**. La seguridad no depende de que el modelo "se porte bien".
8. **Ciberseguridad responsable:** las herramientas de red se limitan al **propio equipo y a la red local configurada por el usuario** (rangos privados RFC 1918 declarados en ajustes), sin escaneo de terceros.

Controles añadidos tras la revisión de la Fase 5:

- **Expresiones regulares del modelo** (`code_search`): se evalúan con el módulo `regex` con tiempo límite por línea (0,25 s) y un presupuesto total de 20 s. La búsqueda libera el GIL, así que una expresión catastrófica como `(a|aa)+$` no bloquea el servidor. Los patrones de `logs_analyze` están acotados (`.{0,80}`) y las líneas se recortan a 2000 caracteres.
- **Memoria acotada:** los logs se leen línea a línea desde el final (máx. 20 MB y 100 000 líneas), y `ioc_match` calcula los hashes por fragmentos.
- **Recorridos sin enlaces:** `project_tree`, `code_search` e `ioc_match` no siguen symlinks ni *junctions* (al contrario que `os.walk` en Windows) y tienen un tope de entradas visitadas.
- **Nombres que Windows reinterpreta:** se rechazan los componentes con punto o espacio final (`.env.` es `.env`) y los nombres de dispositivo (`CON`, `NUL`, `COM1`…). Además, `file_write` no escribe dentro de `.git`, crea el temporal con un nombre aleatorio y `O_EXCL`, y no sigue un enlace colocado en el lugar de la copia `.milt.bak`.
- **Solo herramientas del perfil:** si el modelo llama a una herramienta del registro que no se le ofreció en ese turno, la llamada se rechaza.
- **Solo administradores:** autorizar carpetas (`PUT /settings/allowed-roots`) y ejecutar scripts.
- **Scripts:** el archivo se abre en Windows **sin compartir la escritura** desde la verificación del hash hasta que termina la ejecución, para que no pueda cambiar entre ambas (TOCTOU). Los argumentos por defecto no pueden empezar por `-`, y la confirmación los muestra en JSON. El proceso arranca **suspendido** y solo se reanuda tras entrar en el Job Object, así que ningún proceso hijo escapa de los límites.
- **Cancelación:** si se cancela una respuesta durante una herramienta, el script se mata en menos de un segundo, y la ejecución queda registrada como `cancelled` en el historial y en la auditoría.
- **Historial:** de `file_write` solo se guarda la longitud del contenido, nunca el texto. Las cadenas largas se recortan y se conservan las últimas 5000 ejecuciones por usuario.
- **Red propia:** solo los rangos `10/8`, `172.16/12`, `192.168/16`, `127/8`, `169.254/16`, `::1`, `fe80::/10` y `fc00::/7`. Quedan fuera `0.0.0.0`, CGNAT, los rangos de documentación, 6to4 y NAT64, que `is_private` sí admitía.
- **Voz:** el contenedor se decodifica con el formato **forzado** según la firma detectada, por lo que FFmpeg no prueba demultiplexores como `concat` o `hls`. Además, se detiene al superar `MILT_VOICE_MAX_SECONDS` (120 s), antes de cargar Whisper.

### 4.1 Memoria y documentos (Fase 4)

- **Fragmentos de documentos = datos no confiables.** Nunca van en el mensaje de sistema: se insertan en el mensaje del usuario entre marcas `<<<DOC {nonce}>>> … <<<FIN {nonce}>>>`, con un nonce aleatorio por turno. Así el contenido no puede cerrar el bloque ni hacerse pasar por instrucciones del sistema. Los **recuerdos** (aprobados por el usuario) sí van en el sistema.
- **Recursos acotados en la ingesta:** presupuesto de caracteres extraídos (`max_document_chunks × chunk_chars`), máximo de 200 000 caracteres por bloque, ZIP de ≤ 50 MB descomprimidos y ratio ≤ 150, y parseo en un **subproceso con límite de tiempo** (`MILT_PARSE_TIMEOUT_SECONDS`). Un PDF de pocos KB que se expande a millones de caracteres se corta en la primera página.
- **Cuotas por usuario:** documentos, bytes y fragmentos indexados (Qdrant embebido guarda los vectores en RAM).
- **Sin bloqueos de escritura durante llamadas externas:** nunca se espera a Ollama ni a Qdrant con una transacción de escritura de SQLite abierta.
- **Sugerencias de memoria:** se descartan si parecen secretos (contraseñas, claves, PIN, IBAN, CVV, tarjetas validadas con Luhn, prefijos de tokens `sk-`, `ghp_`, `AKIA`, JWT…). Nada se guarda sin aprobación.
- **Borrado de usuario:** además de la cascada SQL, se eliminan sus vectores y sus archivos. Al arrancar se barren los archivos huérfanos.

## 5. Validación de entradas e inyección

- **SQL:** solo ORM y consultas parametrizadas de SQLAlchemy, nunca concatenación de texto. Las consultas FTS se escapan mediante el repositorio.
- **Pydantic** en todas las entradas, con límites de longitud (mensaje ≤ 32 k caracteres, título ≤ 200).
- **Subidas:** como máximo 50 MB (configurable), MIME detectado por contenido, extensión en lista blanca, nombre en disco = UUID, y sin macros (DOCX/XLSX se leen como datos con `openpyxl` `read_only=True` y `data_only=True`). Límites de páginas, filas y fragmentos contra bombas de descompresión.
- **Salida en el frontend:** el Markdown se renderiza **sin HTML crudo** (`react-markdown` sin `rehype-raw`). Los enlaces llevan `rel="noopener noreferrer"`. Nada de `dangerouslySetInnerHTML`.

## 6. Comunicaciones y cabeceras

- **Servidor:** HTTPS obligatorio (Caddy con TLS 1.2+ y preferencia por 1.3), HSTS, redirección de 80 a 443 y WSS.
- **Local:** el backend escucha **solo en `127.0.0.1`**. Se valida que `Host` sea `127.0.0.1:<puerto>` o `localhost:<puerto>` (contra DNS rebinding). CORS permite únicamente el origen de Tauri (`http://tauri.localhost` / `tauri://localhost`) y el de Vite en desarrollo.
- Cabeceras: `Content-Security-Policy` (`default-src 'self'`; `connect-src` limitado al backend), `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`, `frame-ancestors 'none'`.
- Tauri 2: *capabilities* mínimas: la interfaz solo puede escuchar eventos y llamar a los comandos propios de MILT. No hay plugin *shell*, ni acceso a archivos o red. La ventana no carga nada que no sea la interfaz empaquetada; los enlaces externos (`http`, `https`, `mailto`) se abren en el navegador. CSP estricta, sin scripts en línea.
- El backend de escritorio fija su configuración en código (`127.0.0.1`, CORS solo de Tauri, registro cerrado): un `.env` o variables `MILT_*` ajenas no la cambian.
- **Un solo backend por carpeta de datos:** bloqueo del sistema operativo sobre `milt.lock`.
- **Descarga de modelos:** solo administradores, en local y del registro oficial de Ollama (se rechazan nombres con otro servidor).
- Instalar o abrir Ollama: programas y argumentos fijos en el código nativo; la interfaz no elige qué se ejecuta.

## 7. Secretos

- `.env` para desarrollo (en `.gitignore`) y `.env.example` sin valores reales.
- En el escritorio, la clave de firma JWT local y la credencial del dispositivo se guardan en el **Administrador de credenciales de Windows** mediante `keyring`.
- En el servidor, variables de entorno o *Docker secrets*. Rotación documentada.
- Logs con **redacción automática** (procesador de structlog) de `password`, `token`, `authorization` y `api_key`. El contenido de los mensajes **no** se registra salvo que se active el modo depuración local.

## 8. Auditoría

Se registran, como mínimo: login y logout (con éxito y fallidos), cambios de contraseña, creación o revocación de sesiones, **cada ejecución de herramienta** (decisión y resultado), cambios de política o de raíces permitidas, activación de sincronización o acceso remoto, borrados de memoria y acciones de admin.
Cada registro guarda `prev_hash` (hash encadenado), lo que permite detectar alteraciones del historial. `audit_log.user_id` **no tiene clave foránea** a propósito: un `ON DELETE SET NULL` reescribiría filas incluidas en el hash al borrar un usuario y rompería la cadena.

## 9. Pruebas de seguridad (Fase 8, y continuas desde la Fase 2)

- Tests de authz por endpoint, IDOR, *path traversal* (`..\`, symlinks, UNC, ADS), inyección SQL o FTS y límites de subida.
- `pip-audit` / `uv` audit, `pnpm audit`, `bandit` y `cargo audit` en CI.
- OWASP ZAP *baseline* contra el perfil servidor antes del despliegue.
