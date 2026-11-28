//! Ajustes de WebView2 que Tauri no expone.

use tauri::{Manager, Runtime, WebviewWindow};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::ProcessFailedEventHandler;
use windows::core::Interface;

use crate::{log_error, log_warn};

/// Deja WebView2 como se comportaba Electron en el TPV: sin menú contextual del
/// navegador, sin zoom con dos dedos ni deslizar para ir atrás en las pantallas
/// táctiles, y con la pantalla de error si el proceso de la página se cae.
pub fn tune<R: Runtime>(window: &WebviewWindow<R>) {
    let app = window.app_handle().clone();
    let result = window.with_webview(move |webview| unsafe {
        let apply = || -> windows::core::Result<()> {
            let core = webview.controller().CoreWebView2()?;
            let settings = core.Settings()?;
            settings.SetAreDefaultContextMenusEnabled(false)?;
            settings.SetIsStatusBarEnabled(false)?;
            if let Ok(s5) = settings.cast::<ICoreWebView2Settings5>() {
                s5.SetIsPinchZoomEnabled(false)?;
            }
            if let Ok(s6) = settings.cast::<ICoreWebView2Settings6>() {
                s6.SetIsSwipeNavigationEnabled(false)?;
            }
            if let Ok(s4) = settings.cast::<ICoreWebView2Settings4>() {
                s4.SetIsGeneralAutofillEnabled(false)?;
                s4.SetIsPasswordAutosaveEnabled(false)?;
            }

            // Si el proceso de la página se cae (memoria, GPU en un equipo
            // viejo), la ventana se queda en blanco sin que falle ninguna
            // carga. Se cubre con la pantalla de error y su Reintentar.
            let handle = app.clone();
            let handler = ProcessFailedEventHandler::create(Box::new(move |_, args| {
                let kind = args
                    .and_then(|a| {
                        let mut k = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                        a.ProcessFailedKind(&mut k).ok().map(|_| k)
                    })
                    .unwrap_or_default();
                log_error!(
                    "[carga] el proceso de WebView2 ha terminado (tipo {})",
                    kind.0
                );
                if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
                    || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE
                    || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
                {
                    crate::show_error(
                        &handle,
                        "RENDER_GONE",
                        "La aplicación se ha cerrado inesperadamente",
                    );
                }
                Ok(())
            }));
            let mut token = Default::default();
            core.add_ProcessFailed(&handler, &mut token)?;
            Ok(())
        };
        if let Err(e) = apply() {
            log_warn!("No se han podido aplicar los ajustes de WebView2: {e}");
        }
    });
    if let Err(e) = result {
        log_warn!("No se ha podido acceder a WebView2: {e}");
    }
}
