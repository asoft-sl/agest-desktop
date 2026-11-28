//! Asoft TPV de escritorio.
//!
//! Envuelve el TPV web (https://apptpv.asoft.es) en una ventana nativa con el
//! WebView del sistema (WebView2 en Windows, que ya viene con Windows 10/11 y
//! se comparte con Edge) en lugar de un Chromium propio como hacía Electron:
//! el instalador pasa de ~100 MB a unos pocos, arranca antes y usa bastante
//! menos memoria, que es lo que más se nota en los TPV con poco equipo.
//!
//! Lo que la página ve es el mismo `window.electron` de siempre (ver
//! `bridge.js`), así que el TPV web no distingue una versión de la otra.

pub mod logs;
mod migrate;
pub mod printing;
pub mod updater;

#[cfg(windows)]
mod webview2;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;
use tauri::webview::PageLoadEvent;
use tauri::{AppHandle, Manager, Runtime, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

pub const PROD_URL: &str = "https://apptpv.asoft.es";
const MAIN: &str = "main";

/// Lo que puede tardar la carga del TPV sin darse por fallida.
const PAGE_LOAD_TIMEOUT: Duration = Duration::from_secs(20);
/// Margen para que el TPV conteste (`page_alive`) una vez cargado.
const ALIVE_GRACE: Duration = Duration::from_secs(10);

/// Ajustes de Chromium para WebView2.
///
/// - Los tres primeros `disable-features` son los que pone Tauri por defecto
///   (fijarlos aquí los sustituye).
/// - Sin estrangular temporizadores ni el renderer en segundo plano: el TPV
///   sondea las comandas cada 5 s y tiene que imprimirlas aunque la ventana
///   quede tapada o minimizada.
/// - Sin traductor, sin el aviso de "abrir con" y sin el escáner de SmartScreen
///   en cada petición, que en un equipo lento se nota.
///
/// Todas las ventanas tienen que usar los mismos: WebView2 comparte un único
/// entorno por carpeta de datos y se niega a crear otro con argumentos
/// distintos (HRESULT 0x8007139F).
#[cfg(windows)]
pub(crate) const BROWSER_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,Translate,msEdgeTranslate \
--disable-background-timer-throttling --disable-renderer-backgrounding --disable-backgrounding-occluded-windows";

#[derive(Default)]
struct LoadMonitor {
    /// Cada carga del TPV tiene su número; un temporizador de una carga
    /// anterior no puede tumbar la actual.
    generation: AtomicU64,
    finished: AtomicU64,
    alive: AtomicBool,
    loader: Mutex<Option<url::Url>>,
}

fn is_app_url(url: &url::Url) -> bool {
    url.origin() == url::Url::parse(PROD_URL).unwrap().origin()
}

/// Sustituye lo que haya en la ventana por la pantalla de error, con el motivo
/// y el botón de reintentar.
pub fn show_error<R: Runtime>(app: &AppHandle<R>, code: &str, message: &str) {
    log_error!("[carga] {PROD_URL} -> {code}: {message}");
    let monitor = app.state::<LoadMonitor>();
    // Invalida los temporizadores de la carga que ha fallado.
    monitor.generation.fetch_add(1, Ordering::SeqCst);
    let (Some(window), Some(mut url)) = (
        app.get_webview_window(MAIN),
        monitor
            .loader
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone(),
    ) else {
        return;
    };
    url.query_pairs_mut()
        .clear()
        .append_pair("error", message)
        .append_pair("code", code);
    let _ = window.navigate(url);
}

fn load_loader<R: Runtime>(app: &AppHandle<R>) {
    let monitor = app.state::<LoadMonitor>();
    monitor.generation.fetch_add(1, Ordering::SeqCst);
    let loader = monitor
        .loader
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if let (Some(window), Some(url)) = (app.get_webview_window(MAIN), loader) {
        let _ = window.navigate(url);
    }
}

fn on_page_load<R: Runtime>(window: &WebviewWindow<R>, event: PageLoadEvent, url: &url::Url) {
    if !is_app_url(url) {
        return;
    }
    let app = window.app_handle().clone();
    let monitor = app.state::<LoadMonitor>();

    match event {
        PageLoadEvent::Started => {
            // Solo las cargas de documento llegan aquí: la navegación interna
            // de la SPA (history.pushState) no, así que este reloj no puede
            // saltar con el TPV ya funcionando.
            let generation = monitor.generation.fetch_add(1, Ordering::SeqCst) + 1;
            monitor.alive.store(false, Ordering::SeqCst);
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(PAGE_LOAD_TIMEOUT).await;
                let monitor = app.state::<LoadMonitor>();
                if monitor.generation.load(Ordering::SeqCst) == generation
                    && monitor.finished.load(Ordering::SeqCst) != generation
                    && !monitor.alive.load(Ordering::SeqCst)
                {
                    show_error(
                        &app,
                        "TIMEOUT",
                        &format!(
                            "El servidor no respondió en {} s",
                            PAGE_LOAD_TIMEOUT.as_secs()
                        ),
                    );
                }
            });
        }
        PageLoadEvent::Finished => {
            let generation = monitor.generation.load(Ordering::SeqCst);
            monitor.finished.store(generation, Ordering::SeqCst);
            if !cfg!(debug_assertions) {
                let _ = window.set_fullscreen(true);
            }
            // Si la carga falló, WebView2 enseña su propia página de error, que
            // no ejecuta el puente: el TPV no contesta y se sustituye por la
            // nuestra.
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(ALIVE_GRACE).await;
                let monitor = app.state::<LoadMonitor>();
                if monitor.generation.load(Ordering::SeqCst) == generation
                    && !monitor.alive.load(Ordering::SeqCst)
                {
                    show_error(
                        &app,
                        "NO_RESPONSE",
                        "La aplicación no ha llegado a arrancar",
                    );
                }
            });
        }
    }
}

#[tauri::command]
fn retry_load<R: Runtime>(app: AppHandle<R>) {
    log_info!("[carga] reintentar");
    load_loader(&app);
}

#[tauri::command]
fn report_load_error<R: Runtime>(
    app: AppHandle<R>,
    webview: tauri::Webview<R>,
    code: String,
    message: String,
) {
    // Solo la ventana del TPV puede pedirlo (lo limita su capability), y solo
    // mientras muestra el TPV.
    if webview.url().map(|u| is_app_url(&u)).unwrap_or(false) {
        show_error(&app, &code, &message);
    }
}

#[tauri::command]
fn page_alive<R: Runtime>(app: AppHandle<R>) {
    app.state::<LoadMonitor>()
        .alive
        .store(true, Ordering::SeqCst);
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AppInfo {
    version: String,
    platform: &'static str,
    shell: &'static str,
}

#[tauri::command]
fn app_info<R: Runtime>(app: AppHandle<R>) -> AppInfo {
    AppInfo {
        version: app.package_info().version.to_string(),
        platform: std::env::consts::OS,
        shell: "tauri",
    }
}

#[tauri::command]
fn main_log_get() -> Vec<logs::Entry> {
    logs::recent(200)
}

#[tauri::command]
fn migration_done<R: Runtime>(app: AppHandle<R>) {
    migrate::mark_done(&app);
}

/// Autoprueba de impresión:
/// `asoft-tpv --selftest [impresora] [--selftest-comanda impresora] [--selftest-out fichero]`.
/// Abre `selftest.html` en vez del TPV, imprime un ticket y una comanda y sale
/// con 0 si las dos llegaron a la cola de impresión.
#[derive(Default)]
struct Selftest {
    printer: Option<String>,
    comanda: Option<String>,
    form: Option<String>,
    out: Option<std::path::PathBuf>,
}

fn selftest_from_args() -> Option<Selftest> {
    let args: Vec<String> = std::env::args().collect();
    let pos = args.iter().position(|a| a == "--selftest")?;
    let mut cfg = Selftest::default();
    if let Some(p) = args.get(pos + 1).filter(|a| !a.starts_with("--")) {
        cfg.printer = Some(p.clone());
    }
    if let Some(i) = args.iter().position(|a| a == "--selftest-comanda") {
        cfg.comanda = args.get(i + 1).cloned();
    }
    if let Some(i) = args.iter().position(|a| a == "--selftest-form") {
        cfg.form = args.get(i + 1).cloned();
    }
    if let Some(i) = args.iter().position(|a| a == "--selftest-out") {
        cfg.out = args.get(i + 1).map(Into::into);
    }
    Some(cfg)
}

#[tauri::command]
fn selftest_done<R: Runtime>(app: AppHandle<R>, report: serde_json::Value) {
    let Some(cfg) = app.try_state::<Selftest>() else {
        return;
    };
    let ok = report
        .get("ok")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let full = serde_json::json!({ "report": report, "log": logs::recent(200) });
    let text = serde_json::to_string_pretty(&full).unwrap_or_default();
    println!("{text}");
    if let Some(out) = &cfg.out {
        let _ = std::fs::write(out, &text);
    }
    log_info!("[autoprueba] {}", if ok { "correcta" } else { "fallida" });
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        // Da tiempo a que el sistema termine de pasar el trabajo a la cola.
        tokio::time::sleep(Duration::from_secs(2)).await;
        handle.exit(if ok { 0 } else { 1 });
    });
}

fn bridge_script<R: Runtime>(app: &AppHandle<R>, selftest: bool) -> String {
    let migration = if selftest {
        "null".to_string()
    } else {
        migrate::pending_json(app)
    };
    include_str!("bridge.js")
        .replace("__TPV_VERSION__", &app.package_info().version.to_string())
        .replace("__TPV_MIGRATION__", &migration)
}

fn create_main_window<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<WebviewWindow<R>> {
    let selftest = app.try_state::<Selftest>();
    let page = match selftest.as_ref() {
        Some(cfg) => {
            let mut query = url::form_urlencoded::Serializer::new(String::new());
            if let Some(p) = &cfg.printer {
                query.append_pair("printer", p);
            }
            if let Some(p) = &cfg.comanda {
                query.append_pair("comanda", p);
            }
            if let Some(p) = &cfg.form {
                query.append_pair("form", p);
            }
            format!("selftest.html?{}", query.finish())
        }
        None => "index.html".to_string(),
    };
    let builder = WebviewWindowBuilder::new(app, MAIN, WebviewUrl::App(page.into()))
        .title("Asoft TPV")
        .inner_size(1024.0, 768.0)
        .min_inner_size(640.0, 480.0)
        .center()
        .fullscreen(!cfg!(debug_assertions) && selftest.is_none())
        .initialization_script(bridge_script(app, selftest.is_some()))
        .zoom_hotkeys_enabled(false)
        .on_page_load(|window, payload| on_page_load(&window, payload.event(), payload.url()))
        // Enlaces con target="_blank" (avisos legales, descarga manual del
        // instalador): al navegador del sistema, no a otra ventana del TPV.
        .on_new_window(|url, _features| {
            if matches!(url.scheme(), "https" | "http") {
                if let Err(e) = open::that_detached(url.as_str()) {
                    log_warn!("No se ha podido abrir {url}: {e}");
                }
            }
            tauri::webview::NewWindowResponse::Deny
        });

    #[cfg(windows)]
    let builder = builder.additional_browser_args(BROWSER_ARGS);

    let window = builder.build()?;
    *app.state::<LoadMonitor>()
        .loader
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = window.url().ok();

    #[cfg(windows)]
    webview2::tune(&window);

    Ok(window)
}

fn focus_main<R: Runtime>(app: &AppHandle<R>) {
    if let Some(window) = app.get_webview_window(MAIN) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

#[cfg(windows)]
fn fatal(message: &str) {
    use windows::core::HSTRING;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(format!("No se pudo iniciar la aplicación:\n\n{message}")),
            &HSTRING::from("Asoft TPV"),
            MB_OK | MB_ICONERROR,
        );
    }
}

#[cfg(not(windows))]
fn fatal(message: &str) {
    eprintln!("No se pudo iniciar la aplicación: {message}");
}

pub fn run() {
    let result = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            focus_main(app)
        }))
        .register_asynchronous_uri_scheme_protocol(printing::PROTOCOL, printing::protocol)
        .manage(LoadMonitor::default())
        .manage(printing::Printer::default())
        .invoke_handler(tauri::generate_handler![
            printing::get_printers,
            printing::print_ticket,
            printing::print_page_ready,
            retry_load,
            report_load_error,
            page_alive,
            app_info,
            main_log_get,
            migration_done,
            selftest_done,
            updater::updater_get_state,
            updater::updater_start,
            updater::updater_install,
            updater::updater_finish,
            updater::updater_check,
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            logs::init(&handle);
            log_info!(
                "Asoft TPV {} ({})",
                handle.package_info().version,
                std::env::consts::OS
            );
            app.manage(updater::Updater::new(
                &handle.package_info().version.to_string(),
            ));
            let selftest = selftest_from_args();
            let testing = selftest.is_some();
            if let Some(cfg) = selftest {
                app.manage(cfg);
            }
            create_main_window(&handle)?;
            if !testing {
                updater::start(&handle);
            }
            Ok(())
        })
        .run(tauri::generate_context!());

    if let Err(e) = result {
        fatal(&e.to_string());
    }
}
