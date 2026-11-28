//! Log del proceso principal.
//!
//! Igual que en la versión de Electron, se guardan las últimas 500 líneas en
//! memoria para la pantalla de Ajustes del TPV (`window.electron.mainLog`) y se
//! reenvía cada línea nueva como evento `main-log:entry`. Además se escribe en
//! un fichero (`tpv.log`, rotado a 1 MB) porque en un TPV nadie mira la consola
//! y es lo único que queda cuando la aplicación ya se ha cerrado.

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

const MAX_ENTRIES: usize = 500;
const MAX_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Serialize)]
pub struct Entry {
    pub t: u128,
    pub level: &'static str,
    pub message: String,
    pub args: Vec<String>,
}

struct Logger {
    buffer: VecDeque<Entry>,
    file: Option<File>,
    path: Option<PathBuf>,
    written: u64,
    app: Option<AppHandle>,
}

fn logger() -> &'static Mutex<Logger> {
    static LOGGER: OnceLock<Mutex<Logger>> = OnceLock::new();
    LOGGER.get_or_init(|| {
        Mutex::new(Logger {
            buffer: VecDeque::with_capacity(MAX_ENTRIES),
            file: None,
            path: None,
            written: 0,
            app: None,
        })
    })
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default()
}

/// Engancha el log a la aplicación: a partir de aquí cada línea va también al
/// fichero y a la página.
pub fn init(app: &AppHandle) {
    let path = app.path().app_log_dir().ok().map(|dir| {
        let _ = fs::create_dir_all(&dir);
        dir.join("tpv.log")
    });

    let mut l = logger().lock().unwrap_or_else(|e| e.into_inner());
    l.app = Some(app.clone());
    if let Some(path) = path {
        l.written = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        l.file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok();
        l.path = Some(path);
    }
}

pub fn push(level: &'static str, message: impl Into<String>) {
    let entry = Entry {
        t: now_ms(),
        level,
        message: message.into(),
        args: Vec::new(),
    };

    let mut l = logger().lock().unwrap_or_else(|e| e.into_inner());

    let line = format!("[{}] [{}] {}\n", entry.t, entry.level, entry.message);
    eprint!("{line}");

    if l.written > MAX_FILE_BYTES {
        if let Some(path) = l.path.clone() {
            l.file = None;
            let _ = fs::rename(&path, path.with_extension("log.1"));
            l.file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .ok();
            l.written = 0;
        }
    }
    if let Some(file) = l.file.as_mut() {
        if file.write_all(line.as_bytes()).is_ok() {
            l.written += line.len() as u64;
        }
    }

    l.buffer.push_back(entry.clone());
    while l.buffer.len() > MAX_ENTRIES {
        l.buffer.pop_front();
    }

    // Se emite con el cerrojo tomado a propósito: así las líneas llegan a la
    // página en el mismo orden en que se escribieron (`emit` no vuelve a
    // escribir en el log, así que no hay riesgo de bloqueo).
    if let Some(app) = l.app.as_ref() {
        let _ = app.emit("main-log:entry", &entry);
    }
}

pub fn recent(limit: usize) -> Vec<Entry> {
    let l = logger().lock().unwrap_or_else(|e| e.into_inner());
    let skip = l.buffer.len().saturating_sub(limit);
    l.buffer.iter().skip(skip).cloned().collect()
}

#[macro_export]
macro_rules! log_info {
    ($($arg:tt)*) => { $crate::logs::push("log", format!($($arg)*)) };
}

#[macro_export]
macro_rules! log_warn {
    ($($arg:tt)*) => { $crate::logs::push("warn", format!($($arg)*)) };
}

#[macro_export]
macro_rules! log_error {
    ($($arg:tt)*) => { $crate::logs::push("error", format!($($arg)*)) };
}
