//! Impresión de tickets.
//!
//! Sustituye a electron-pos-printer conservando su contrato con el TPV web:
//! `window.electron.printTicket(data, options)` recibe las mismas líneas
//! (`[{ type: 'text', value: '<html>', style: {...} }]`) y las mismas opciones
//! (`printerName`, `silent`, `preview`, `pageSize`, `copies`...), y resuelve
//! cuando el trabajo ha llegado a la cola de la impresora.
//!
//! Cómo se imprime:
//!
//! 1. El documento se maqueta en una ventana oculta (`printer`) que carga el
//!    HTML desde un protocolo propio (`tpvprint://`), al ancho del rollo en
//!    píxeles CSS, igual que hacía la librería.
//! 2. La página avisa (`print_page_ready`) cuando ha cargado imágenes y fuentes,
//!    con el alto que ocupa el ticket.
//! 3. Se decide el papel (`paper::resolve_page`): el formulario del rollo que
//!    declare el driver o, si no hay, el ancho del rollo por el alto del ticket.
//! 4. Se imprime con el motor del sistema: `ICoreWebView2_16::Print` en Windows
//!    (sin diálogo, a la impresora indicada) y `WebKitPrintOperation` en Linux.
//!
//! Las impresiones van de una en una: comparten la ventana oculta, y una
//! impresora térmica tampoco imprime dos tickets a la vez. La ventana se cierra
//! sola tras un rato sin imprimir para devolver la memoria en equipos justos.

pub mod paper;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(windows)]
use windows as platform;

#[cfg(not(any(windows, target_os = "linux")))]
mod platform {
    use super::*;
    pub fn list_printers() -> Vec<PrinterInfo> {
        Vec::new()
    }
    pub fn paper_forms(_printer: Option<&str>) -> Vec<paper::PaperForm> {
        Vec::new()
    }
    pub async fn print<R: tauri::Runtime>(
        _window: &tauri::WebviewWindow<R>,
        _job: &PlatformJob,
    ) -> Result<(), String> {
        Err("La impresión directa no está disponible en este sistema".into())
    }
}

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tauri::http::{header, Response, StatusCode};
use tauri::{
    AppHandle, LogicalSize, Manager, Runtime, State, UriSchemeContext, UriSchemeResponder,
    WebviewUrl, WebviewWindow, WebviewWindowBuilder,
};
use tokio::sync::oneshot;

use crate::{log_error, log_info, log_warn};
use paper::PageSpec;

pub const PROTOCOL: &str = "tpvprint";
const WINDOW_LABEL: &str = "printer";

/// Lo que puede tardar el documento en cargar (imágenes incluidas) antes de
/// darlo por imposible.
const RENDER_TIMEOUT: Duration = Duration::from_secs(20);

/// Lo que se espera a que el sistema confirme que el trabajo está en la cola.
/// Una impresora térmica dormida tarda unos segundos en despertar; una apagada
/// no contesta nunca, y entonces se responde como hacía la librería, con un
/// `[TimedOutError]` que el TPV trata como "no confirmado" sin reintentar.
const SPOOL_TIMEOUT: Duration = Duration::from_secs(45);

/// Tras este tiempo sin imprimir se cierra la ventana oculta.
const IDLE_CLOSE: Duration = Duration::from_secs(120);

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrinterInfo {
    pub name: String,
    pub display_name: String,
    pub description: String,
    pub status: u32,
    pub is_default: bool,
    pub options: Map<String, Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PrintOptions {
    pub preview: bool,
    pub silent: bool,
    pub print_background: Option<bool>,
    pub copies: Option<u32>,
    pub printer_name: Option<String>,
    /// `'80mm'` o `{ width, height }` en píxeles.
    pub page_size: Option<Value>,
}

/// Lo que necesita el motor de cada sistema para imprimir.
#[derive(Debug, Clone)]
pub struct PlatformJob {
    pub printer_name: Option<String>,
    pub page: PageSpec,
    pub copies: u32,
    pub print_background: bool,
    pub silent: bool,
}

#[derive(Default)]
pub struct Printer {
    /// Una impresión detrás de otra.
    queue: tokio::sync::Mutex<()>,
    next_job: AtomicU64,
    /// Documento de cada trabajo, servido por el protocolo `tpvprint://`.
    documents: Mutex<HashMap<u64, String>>,
    /// Quien espera a que la página del trabajo esté lista.
    pending: Mutex<HashMap<u64, oneshot::Sender<f64>>>,
    last_used: Mutex<Option<Instant>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Sirve el documento de un trabajo: `tpvprint://localhost/<id>`.
pub fn protocol<R: Runtime>(
    ctx: UriSchemeContext<'_, R>,
    request: tauri::http::Request<Vec<u8>>,
    responder: UriSchemeResponder,
) {
    let state = ctx.app_handle().state::<Printer>();
    let id = request.uri().path().trim_matches('/').parse::<u64>().ok();
    let doc = id.and_then(|id| lock(&state.documents).get(&id).cloned());

    let response = match doc {
        Some(html) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
            .header(header::CACHE_CONTROL, "no-store")
            .body(html.into_bytes()),
        None => Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Vec::new()),
    };
    responder.respond(response.expect("respuesta del protocolo de impresión"));
}

fn job_url(id: u64) -> url::Url {
    // En Windows (y Android) los protocolos propios se sirven como
    // `http://<protocolo>.localhost`; en el resto, con su propio esquema.
    let raw = if cfg!(windows) {
        format!("http://{PROTOCOL}.localhost/{id}")
    } else {
        format!("{PROTOCOL}://localhost/{id}")
    };
    url::Url::parse(&raw).expect("URL del trabajo de impresión")
}

/// Estilos de la página de electron-pos-printer (renderer/index.css), para que
/// un ticket salga igual que antes: mismo margen del cuerpo, mismas tablas.
///
/// La única diferencia: los tickets del TPV llevan `page-break-after: always` en
/// su contenedor, y como cada impresión es un único documento eso solo añade
/// una página en blanco al final; en un rollo, otro trozo de papel en blanco.
/// Se anulan los saltos forzados.
const BASE_CSS: &str = r#"
@page { margin: 0; }
#main, #main * { page-break-after: auto !important; break-after: auto !important; }
body { font-size: 12px; }
.barcode-container::after { content: ''; display: table; clear: both; }
.font { font-size: 12px; margin: 0 15px; }
table { width: 100%; display: table; border-collapse: collapse; border-spacing: 0; font-family: monospace, cursive; }
table tbody { border-top: 1px solid #999; }
table th, table td { padding: 7px 2px; }
table tr { border-bottom: 1px dotted #999; padding: 5px 0; text-align: center; }
table img { max-height: 40px; }
"#;

/// Monta las líneas como hacía la librería (un `div` con `innerHTML` y el
/// estilo de la línea) y avisa al proceso principal con el alto del ticket.
const RENDER_JS: &str = r#"
(function () {
  var main = document.getElementById('main');
  function applyStyle(el, style) {
    if (!style) return;
    Object.keys(style).forEach(function (k) { if (style[k]) el.style[k] = style[k]; });
  }
  LINES.forEach(function (line) {
    if (line.type === 'image' && (line.url || line.path)) {
      var box = document.createElement('div');
      box.style.width = '100%';
      box.style.display = 'flex';
      box.style.justifyContent = line.position || 'left';
      var img = document.createElement('img');
      img.src = line.url || line.path;
      if (line.width) img.style.width = line.width;
      if (line.height) img.style.height = line.height;
      applyStyle(img, line.style);
      box.appendChild(img);
      main.appendChild(box);
      return;
    }
    var div = document.createElement('div');
    div.innerHTML = line.value == null ? '' : String(line.value);
    applyStyle(div, line.style);
    main.appendChild(div);
  });

  function report() {
    var b = document.body;
    var cs = getComputedStyle(b);
    var height = Math.ceil(b.offsetHeight + parseFloat(cs.marginTop || 0) + parseFloat(cs.marginBottom || 0));
    window.__TAURI_INTERNALS__.invoke('print_page_ready', { job: JOB, height: height });
  }
  function ready() {
    var fonts = document.fonts && document.fonts.ready ? document.fonts.ready : Promise.resolve();
    // Una fuente que no llega no puede dejar el ticket sin imprimir.
    Promise.race([fonts, new Promise(function (r) { setTimeout(r, 3000); })]).then(function () {
      setTimeout(report, 0);
    });
  }
  if (document.readyState === 'complete') ready();
  else window.addEventListener('load', ready);
})();
"#;

/// El documento HTML de un trabajo.
pub fn build_document(job: u64, lines: &[Value], width_px: f64) -> String {
    // Las líneas van como literal JSON dentro de un <script>: un `</script>` en
    // el HTML de un ticket cerraría la etiqueta. Fuera de las cadenas un JSON no
    // tiene '<', así que escaparlo siempre como < es seguro.
    let json = serde_json::to_string(lines)
        .unwrap_or_else(|_| "[]".into())
        .replace('<', "\\u003c");
    format!(
        "<!DOCTYPE html><html lang=\"es\"><head><meta charset=\"UTF-8\">\
<meta name=\"viewport\" content=\"width={width_px}\">\
<title>Vista previa del ticket</title><style>{BASE_CSS}</style></head>\
<body><section id=\"main\" style=\"width:100%;margin:0\"></section>\
<script>var JOB = {job}; var LINES = {json};{RENDER_JS}</script></body></html>"
    )
}

/// Ancho del rollo en micras a partir de `pageSize`. Un objeto `{ width,
/// height }` va en píxeles, como en la librería.
fn requested_roll(page_size: &Option<Value>) -> (f64, Option<f64>) {
    match page_size {
        Some(Value::String(s)) => (paper::roll_microns(s).unwrap_or(58_000.0), None),
        Some(Value::Object(o)) => {
            let w = o.get("width").and_then(Value::as_f64).unwrap_or(219.0);
            let h = o.get("height").and_then(Value::as_f64);
            (paper::px_to_microns(w), h.map(paper::px_to_microns))
        }
        // Sin tamaño, la librería usaba 58 mm.
        _ => (58_000.0, None),
    }
}

#[tauri::command]
pub async fn get_printers() -> Result<Vec<PrinterInfo>, String> {
    tauri::async_runtime::spawn_blocking(platform::list_printers)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn print_page_ready(state: State<'_, Printer>, job: u64, height: f64) {
    if let Some(tx) = lock(&state.pending).remove(&job) {
        let _ = tx.send(height);
    }
}

#[tauri::command]
pub async fn print_ticket<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, Printer>,
    data: Vec<Value>,
    options: PrintOptions,
) -> Result<bool, String> {
    let _turn = state.queue.lock().await;
    let started = Instant::now();
    let id = state.next_job.fetch_add(1, Ordering::Relaxed) + 1;

    let printer_name = options
        .printer_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    log_info!(
        "[impresion] trabajo {id}: impresora={:?} silent={} preview={} pageSize={}",
        printer_name,
        options.silent,
        options.preview,
        options
            .page_size
            .as_ref()
            .map(|v| v.to_string())
            .unwrap_or_default()
    );

    let result = run_job(&app, &state, id, &data, &options, printer_name.clone()).await;

    lock(&state.documents).remove(&id);
    lock(&state.pending).remove(&id);
    *lock(&state.last_used) = Some(Instant::now());
    schedule_idle_close(app.clone());

    match &result {
        Ok(_) => log_info!(
            "[impresion] trabajo {id} enviado a {:?} en {} ms",
            printer_name,
            started.elapsed().as_millis()
        ),
        Err(e) => log_error!("[impresion] trabajo {id} ha fallado: {e}"),
    }
    result
}

async fn run_job<R: Runtime>(
    app: &AppHandle<R>,
    state: &Printer,
    id: u64,
    data: &[Value],
    options: &PrintOptions,
    printer_name: Option<String>,
) -> Result<bool, String> {
    let (roll, fixed_height) = requested_roll(&options.page_size);
    let width_px = paper::css_width_px(roll);

    lock(&state.documents).insert(id, build_document(id, data, width_px));
    let (tx, rx) = oneshot::channel();
    lock(&state.pending).insert(id, tx);

    let window = render_window(app, id, width_px)?;

    let height_px = match tokio::time::timeout(RENDER_TIMEOUT, rx).await {
        Ok(Ok(h)) => h,
        _ => return Err("No se ha podido preparar el ticket para imprimir".into()),
    };

    if options.preview {
        // Vista previa: se enseña el ticket y no se imprime, como la librería.
        let _ = window.set_size(LogicalSize::new(
            width_px + 40.0,
            height_px.clamp(200.0, 800.0),
        ));
        let _ = window.center();
        let _ = window.show();
        let _ = window.set_focus();
        return Ok(true);
    }

    // El papel: el formulario del rollo si la impresora lo declara.
    let page = match fixed_height {
        Some(h) => PageSpec {
            width_microns: roll,
            height_microns: h,
            form: None,
        },
        None => {
            let name = printer_name.clone();
            let forms = tauri::async_runtime::spawn_blocking(move || {
                platform::paper_forms(name.as_deref())
            })
            .await
            .unwrap_or_default();
            let page = paper::resolve_page(roll, height_px, &forms);
            match &page.form {
                Some(form) => log_info!(
                    "[impresion] {}: {}mm -> {} ({}x{}mm)",
                    printer_name.as_deref().unwrap_or("predeterminada"),
                    roll / 1000.0,
                    form.name,
                    form.width_microns / 1000.0,
                    form.height_microns / 1000.0
                ),
                None => log_info!(
                    "[impresion] {} no declara un formulario de {}mm; formularios: {}. Se imprime a {}x{}mm",
                    printer_name.as_deref().unwrap_or("predeterminada"),
                    roll / 1000.0,
                    if forms.is_empty() {
                        "ninguno".to_string()
                    } else {
                        forms.iter().map(|f| f.name.as_str()).collect::<Vec<_>>().join(", ")
                    },
                    page.width_microns / 1000.0,
                    (page.height_microns / 1000.0).round()
                ),
            }
            page
        }
    };

    let job = PlatformJob {
        printer_name,
        page,
        copies: options.copies.unwrap_or(1).clamp(1, 99),
        print_background: options.print_background.unwrap_or(true),
        silent: options.silent,
    };

    match tokio::time::timeout(SPOOL_TIMEOUT, platform::print(&window, &job)).await {
        Ok(Ok(())) => Ok(true),
        Ok(Err(e)) => Err(e),
        Err(_) => {
            log_warn!(
                "[impresion] trabajo {id}: la impresora no ha confirmado en {SPOOL_TIMEOUT:?}"
            );
            Err("[TimedOutError] Make sure your printer is connected".into())
        }
    }
}

/// La ventana oculta donde se maqueta el ticket, navegada al trabajo `id`.
fn render_window<R: Runtime>(
    app: &AppHandle<R>,
    id: u64,
    width_px: f64,
) -> Result<WebviewWindow<R>, String> {
    let url = job_url(id);

    if let Some(window) = app.get_webview_window(WINDOW_LABEL) {
        let _ = window.hide();
        let _ = window.set_size(LogicalSize::new(width_px, 600.0));
        window.navigate(url).map_err(|e| e.to_string())?;
        return Ok(window);
    }

    let builder = WebviewWindowBuilder::new(app, WINDOW_LABEL, WebviewUrl::CustomProtocol(url))
        .title("Vista previa del ticket")
        .inner_size(width_px, 600.0)
        .visible(false)
        .focused(false)
        .skip_taskbar(true);

    #[cfg(windows)]
    let builder = builder.additional_browser_args(crate::BROWSER_ARGS);

    builder
        .build()
        .map_err(|e| format!("No se ha podido abrir la ventana de impresión: {e}"))
}

fn schedule_idle_close<R: Runtime>(app: AppHandle<R>) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(IDLE_CLOSE + Duration::from_secs(1)).await;
        let state = app.state::<Printer>();
        let idle = lock(&state.last_used)
            .map(|t| t.elapsed() >= IDLE_CLOSE)
            .unwrap_or(true);
        if !idle || state.queue.try_lock().is_err() {
            return;
        }
        if let Some(window) = app.get_webview_window(WINDOW_LABEL) {
            // Una vista previa abierta la cierra quien la está mirando.
            if window.is_visible().unwrap_or(false) {
                return;
            }
            let _ = window.destroy();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_escapes_script_breakers() {
        let lines = vec![serde_json::json!({
            "type": "text",
            "value": "<b>Total</b></script><script>alert(1)</script>",
            "style": {}
        })];
        let doc = build_document(7, &lines, 302.0);
        assert_eq!(doc.matches("</script>").count(), 1);
        assert!(doc.contains("var JOB = 7;"));
        assert!(doc.contains("width=302"));
    }

    #[test]
    fn page_size_parsing() {
        assert_eq!(
            requested_roll(&Some(Value::String("80mm".into()))).0,
            80_000.0
        );
        let (w, h) = requested_roll(&Some(serde_json::json!({"width": 302, "height": 1000})));
        assert!((w - 302.0 * paper::MICRONS_PER_PIXEL).abs() < 0.01);
        assert!(h.is_some());
        assert_eq!(requested_roll(&None).0, 58_000.0);
    }
}
