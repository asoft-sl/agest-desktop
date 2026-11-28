//! Impresión en Linux con WebKitGTK (`WebKitPrintOperation`) sobre CUPS.
//!
//! Los TPV son Windows; esto existe para poder desarrollar y probar la
//! impresión fuera de Windows. CUPS no anuncia formularios como los drivers de
//! Windows, así que el papel es siempre el ancho del rollo por el alto del
//! ticket (lo mismo que hacía Electron en Linux).

use std::process::Command;
use std::sync::{Arc, Mutex};

use gtk::prelude::*;
use serde_json::Map;
use tauri::{Runtime, WebviewWindow};
use tokio::sync::oneshot;
use webkit2gtk::PrintOperationExt;

use super::paper::PaperForm;
use super::{PlatformJob, PrinterInfo};

fn lpstat(args: &[&str]) -> String {
    Command::new("lpstat")
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

pub fn list_printers() -> Vec<PrinterInfo> {
    let default = lpstat(&["-d"])
        .split(':')
        .nth(1)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.contains("no system default"));

    lpstat(&["-e"])
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|name| PrinterInfo {
            name: name.to_string(),
            display_name: name.to_string(),
            description: String::new(),
            status: 0,
            is_default: default.as_deref() == Some(name),
            options: Map::new(),
        })
        .collect()
}

pub fn paper_forms(_printer: Option<&str>) -> Vec<PaperForm> {
    Vec::new()
}

type Done = Arc<Mutex<Option<oneshot::Sender<Result<(), String>>>>>;

fn finish(done: &Done, result: Result<(), String>) {
    if let Some(tx) = done.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = tx.send(result);
    }
}

pub async fn print<R: Runtime>(window: &WebviewWindow<R>, job: &PlatformJob) -> Result<(), String> {
    let (tx, rx) = oneshot::channel();
    let done: Done = Arc::new(Mutex::new(Some(tx)));
    let job = job.clone();

    window
        .with_webview(move |webview| {
            let view = webview.inner();
            let op = webkit2gtk::PrintOperation::new(&view);

            let paper = gtk::PaperSize::new_custom(
                "tpv-ticket",
                "Ticket",
                job.page.width_microns / 1000.0,
                job.page.height_microns / 1000.0,
                gtk::Unit::Mm,
            );
            let setup = gtk::PageSetup::new();
            setup.set_orientation(gtk::PageOrientation::Portrait);
            setup.set_paper_size(&paper);
            setup.set_top_margin(0.0, gtk::Unit::Mm);
            setup.set_bottom_margin(0.0, gtk::Unit::Mm);
            setup.set_left_margin(0.0, gtk::Unit::Mm);
            setup.set_right_margin(0.0, gtk::Unit::Mm);

            let settings = gtk::PrintSettings::new();
            if let Some(name) = &job.printer_name {
                settings.set_printer(name);
            }
            settings.set_n_copies(job.copies as i32);
            settings.set_paper_size(&paper);
            settings.set_orientation(gtk::PageOrientation::Portrait);
            settings.set_use_color(true);

            op.set_page_setup(&setup);
            op.set_print_settings(&settings);

            let on_failed = done.clone();
            op.connect_failed(move |_, err| {
                finish(&on_failed, Err(format!("Error al imprimir: {err}")));
            });
            let on_finished = done.clone();
            op.connect_finished(move |_| finish(&on_finished, Ok(())));

            if job.silent {
                op.print();
            } else {
                let parent = view
                    .toplevel()
                    .and_then(|w| w.downcast::<gtk::Window>().ok());
                op.run_dialog(parent.as_ref());
                // run_dialog vuelve cuando el usuario cierra el diálogo; si
                // cancela, `finished` no llega.
                finish(&done, Ok(()));
            }
        })
        .map_err(|e| e.to_string())?;

    rx.await
        .unwrap_or_else(|_| Err("La impresión se ha interrumpido".into()))
}
