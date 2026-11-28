//! Impresión en Windows con el propio WebView2.
//!
//! `ICoreWebView2_16::Print` imprime la página sin diálogo, en la impresora que
//! se le dice y al tamaño de página que se le pide; resuelve cuando el trabajo
//! está en la cola de Windows (o cuando la impresora no existe). Es el mismo
//! motor de Chromium que usaba Electron, sin un segundo navegador detrás.
//!
//! Los formularios del driver se leen con `DeviceCapabilitiesW` (nombres y
//! tamaños en décimas de milímetro) y el de por defecto con la configuración
//! del driver (`DocumentPropertiesW`), que es lo que devolvía Electron en
//! `printer-capabilities`.

use std::sync::{Arc, Mutex};

use serde_json::{Map, Value};
use tauri::{Runtime, WebviewWindow};
use tokio::sync::oneshot;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::PrintCompletedHandler;
use windows::core::{Interface, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::{DEVMODEW, DM_OUT_BUFFER};
use windows::Win32::Graphics::Printing::{
    ClosePrinter, DocumentPropertiesW, EnumPrintersW, GetDefaultPrinterW, OpenPrinterW,
    PRINTER_ENUM_CONNECTIONS, PRINTER_ENUM_LOCAL, PRINTER_HANDLE, PRINTER_INFO_2W,
};
use windows::Win32::Storage::Xps::{DeviceCapabilitiesW, DC_PAPERNAMES, DC_PAPERS, DC_PAPERSIZE};

use super::paper::PaperForm;
use super::{PlatformJob, PrinterInfo};
use crate::log_warn;

unsafe fn pwstr(p: PWSTR) -> String {
    if p.is_null() {
        String::new()
    } else {
        p.to_string().unwrap_or_default()
    }
}

fn default_printer() -> Option<String> {
    unsafe {
        let mut len = 0u32;
        let _ = GetDefaultPrinterW(None, &mut len);
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u16; len as usize];
        if !GetDefaultPrinterW(Some(PWSTR(buf.as_mut_ptr())), &mut len).as_bool() {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }
}

pub fn list_printers() -> Vec<PrinterInfo> {
    let flags = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
    let default = default_printer();
    unsafe {
        let mut needed = 0u32;
        let mut count = 0u32;
        let _ = EnumPrintersW(flags, PCWSTR::null(), 2, None, &mut needed, &mut count);
        if needed == 0 {
            return Vec::new();
        }
        // Buffer alineado a 8: dentro van estructuras con punteros.
        let mut storage = vec![0u64; (needed as usize).div_ceil(8)];
        let bytes =
            std::slice::from_raw_parts_mut(storage.as_mut_ptr() as *mut u8, storage.len() * 8);
        if let Err(e) = EnumPrintersW(
            flags,
            PCWSTR::null(),
            2,
            Some(bytes),
            &mut needed,
            &mut count,
        ) {
            log_warn!("[impresion] no se han podido listar las impresoras: {e}");
            return Vec::new();
        }
        let infos =
            std::slice::from_raw_parts(storage.as_ptr() as *const PRINTER_INFO_2W, count as usize);

        infos
            .iter()
            .map(|p| {
                let name = pwstr(p.pPrinterName);
                let mut options = Map::new();
                for (key, value) in [
                    ("printer-location", pwstr(p.pLocation)),
                    ("printer-make-and-model", pwstr(p.pDriverName)),
                    ("printer-port", pwstr(p.pPortName)),
                    ("system_driverinfo", pwstr(p.pDriverName)),
                ] {
                    if !value.is_empty() {
                        options.insert(key.into(), Value::String(value));
                    }
                }
                PrinterInfo {
                    display_name: name.clone(),
                    description: pwstr(p.pComment),
                    status: p.Status,
                    is_default: default.as_deref() == Some(name.as_str()),
                    options,
                    name,
                }
            })
            .collect()
    }
}

/// El papel que el driver tiene configurado por defecto (`dmPaperSize`).
fn default_paper_id(printer: &HSTRING) -> Option<i16> {
    unsafe {
        let mut handle = PRINTER_HANDLE::default();
        OpenPrinterW(printer, &mut handle, None).ok()?;
        let size = DocumentPropertiesW(None, handle, printer, None, None, 0);
        let mut id = None;
        if size > 0 {
            let mut storage = vec![0u64; (size as usize).div_ceil(8)];
            let dm = storage.as_mut_ptr() as *mut DEVMODEW;
            let r = DocumentPropertiesW(None, handle, printer, Some(dm), None, DM_OUT_BUFFER.0);
            if r >= 0 {
                id = Some((*dm).Anonymous1.Anonymous1.dmPaperSize);
            }
        }
        let _ = ClosePrinter(handle);
        id
    }
}

pub fn paper_forms(printer: Option<&str>) -> Vec<PaperForm> {
    let name = match printer.map(str::to_owned).or_else(default_printer) {
        Some(n) => n,
        None => return Vec::new(),
    };
    let device = HSTRING::from(name.as_str());

    unsafe {
        let count = DeviceCapabilitiesW(&device, PCWSTR::null(), DC_PAPERS, None, None);
        if count <= 0 {
            return Vec::new();
        }
        let count = count as usize;

        let mut ids = vec![0u16; count];
        let mut sizes = vec![POINT::default(); count];
        // Cada nombre ocupa 64 caracteres, sin terminador si lo llena.
        let mut names = vec![0u16; count * 64];

        if DeviceCapabilitiesW(
            &device,
            PCWSTR::null(),
            DC_PAPERS,
            Some(PWSTR(ids.as_mut_ptr())),
            None,
        ) <= 0
            || DeviceCapabilitiesW(
                &device,
                PCWSTR::null(),
                DC_PAPERSIZE,
                Some(PWSTR(sizes.as_mut_ptr() as *mut u16)),
                None,
            ) <= 0
        {
            return Vec::new();
        }
        let have_names = DeviceCapabilitiesW(
            &device,
            PCWSTR::null(),
            DC_PAPERNAMES,
            Some(PWSTR(names.as_mut_ptr())),
            None,
        ) > 0;

        let default_id = default_paper_id(&device);

        (0..count)
            .map(|i| {
                let raw = &names[i * 64..(i + 1) * 64];
                let end = raw.iter().position(|&c| c == 0).unwrap_or(64);
                let label = if have_names {
                    String::from_utf16_lossy(&raw[..end])
                } else {
                    format!("Papel {}", ids[i])
                };
                PaperForm {
                    name: label,
                    // DC_PAPERSIZE va en décimas de milímetro.
                    width_microns: sizes[i].x as f64 * 100.0,
                    height_microns: sizes[i].y as f64 * 100.0,
                    is_default: default_id == Some(ids[i] as i16),
                }
            })
            .collect()
    }
}

type Done = Arc<Mutex<Option<oneshot::Sender<Result<(), String>>>>>;

fn finish(done: &Done, result: Result<(), String>) {
    if let Some(tx) = done.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = tx.send(result);
    }
}

unsafe fn start_print(
    webview: &tauri::webview::PlatformWebview,
    job: &PlatformJob,
    done: Done,
) -> windows::core::Result<()> {
    let core = webview.controller().CoreWebView2()?;
    let core16: ICoreWebView2_16 = core.cast()?;

    if !job.silent {
        // Impresión con diálogo: lo decide quien está delante.
        core16.ShowPrintUI(COREWEBVIEW2_PRINT_DIALOG_KIND_SYSTEM)?;
        finish(&done, Ok(()));
        return Ok(());
    }

    let env: ICoreWebView2Environment6 = webview.environment().cast()?;
    let settings = env.CreatePrintSettings()?;
    settings.SetOrientation(COREWEBVIEW2_PRINT_ORIENTATION_PORTRAIT)?;
    settings.SetScaleFactor(1.0)?;
    settings.SetPageWidth(job.page.width_inches())?;
    settings.SetPageHeight(job.page.height_inches())?;
    settings.SetMarginTop(0.0)?;
    settings.SetMarginBottom(0.0)?;
    settings.SetMarginLeft(0.0)?;
    settings.SetMarginRight(0.0)?;
    settings.SetShouldPrintBackgrounds(job.print_background)?;
    settings.SetShouldPrintSelectionOnly(false)?;
    settings.SetShouldPrintHeaderAndFooter(false)?;

    let settings2: ICoreWebView2PrintSettings2 = settings.cast()?;
    settings2.SetCopies(job.copies as i32)?;
    settings2.SetPagesPerSide(1)?;
    // Sin CUSTOM, WebView2 ignora el ancho y el alto y usa el papel por
    // defecto del driver.
    settings2.SetMediaSize(COREWEBVIEW2_PRINT_MEDIA_SIZE_CUSTOM)?;
    if let Some(name) = &job.printer_name {
        settings2.SetPrinterName(&HSTRING::from(name.as_str()))?;
    }

    let on_done = done.clone();
    let handler = PrintCompletedHandler::create(Box::new(move |result, status| {
        let outcome = match (result, status) {
            (Ok(()), s) if s == COREWEBVIEW2_PRINT_STATUS_SUCCEEDED => Ok(()),
            (Ok(()), s) if s == COREWEBVIEW2_PRINT_STATUS_PRINTER_UNAVAILABLE => {
                Err("La impresora no está disponible".to_string())
            }
            (Ok(()), _) => Err("La impresora ha rechazado el trabajo".to_string()),
            (Err(e), _) => Err(format!("Error al imprimir: {}", e.message())),
        };
        finish(&on_done, outcome);
        Ok(())
    }));

    core16.Print(&settings, &handler)
}

pub async fn print<R: Runtime>(window: &WebviewWindow<R>, job: &PlatformJob) -> Result<(), String> {
    let (tx, rx) = oneshot::channel();
    let done: Done = Arc::new(Mutex::new(Some(tx)));
    let job = job.clone();
    let on_error = done.clone();

    window
        .with_webview(move |webview| {
            if let Err(e) = unsafe { start_print(&webview, &job, done) } {
                finish(
                    &on_error,
                    Err(format!("Error al imprimir: {}", e.message())),
                );
            }
        })
        .map_err(|e| e.to_string())?;

    rx.await
        .unwrap_or_else(|_| Err("La impresión se ha interrumpido".into()))
}
