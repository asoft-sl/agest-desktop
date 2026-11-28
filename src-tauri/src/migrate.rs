//! Ajustes de la instalación de Electron.
//!
//! La versión de Electron guardaba en el `localStorage` de su partición
//! (`persist:tpv`) la sesión, la tienda, el ejercicio y, sobre todo, la
//! impresora y el papel de cada tipo de documento. WebView2 guarda el suyo en
//! otra carpeta, así que sin esto cada TPV tendría que volver a iniciar sesión y
//! a configurar sus impresoras al pasar a esta versión.
//!
//! Se lee la base de datos LevelDB de Chromium (una copia, para no tocar la
//! original) y el puente inyecta los valores en el `localStorage` del TPV la
//! primera vez, sin pisar nada que ya exista. Cuando la página confirma
//! (`migration_done`), se deja una marca y no se vuelve a leer.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tauri::{AppHandle, Manager, Runtime};

use crate::{log_info, log_warn};

const ORIGIN: &str = "https://apptpv.asoft.es";
const MARKER: &str = "electron-migrated";

fn marker<R: Runtime>(app: &AppHandle<R>) -> Option<PathBuf> {
    app.path().app_data_dir().ok().map(|d| d.join(MARKER))
}

/// Carpeta del `localStorage` de la versión de Electron (`userData` es
/// `%APPDATA%\Asoft TPV`).
fn electron_leveldb<R: Runtime>(app: &AppHandle<R>) -> Option<PathBuf> {
    let dir = app
        .path()
        .config_dir()
        .ok()?
        .join("Asoft TPV")
        .join("Partitions")
        .join("tpv")
        .join("Local Storage")
        .join("leveldb");
    dir.is_dir().then_some(dir)
}

/// Texto de Chromium: el primer byte dice la codificación (1 = Latin-1,
/// 0 = UTF-16LE).
fn decode(bytes: &[u8]) -> Option<String> {
    let (&kind, rest) = bytes.split_first()?;
    match kind {
        1 => Some(rest.iter().map(|&b| b as char).collect()),
        0 => {
            if rest.len() % 2 != 0 {
                return None;
            }
            let units: Vec<u16> = rest
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            String::from_utf16(&units).ok()
        }
        _ => None,
    }
}

/// Las claves del origen del TPV: `_<origen>\0<clave codificada>`.
pub fn parse_entry(key: &[u8], value: &[u8]) -> Option<(String, String)> {
    let prefix = format!("_{ORIGIN}\0");
    let rest = key.strip_prefix(prefix.as_bytes())?;
    Some((decode(rest)?, decode(value)?))
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        // LOCK lo tiene Electron si sigue abierto; la copia no lo necesita.
        if name == "LOCK" || !entry.file_type()?.is_file() {
            continue;
        }
        std::fs::copy(entry.path(), to.join(name))?;
    }
    Ok(())
}

pub fn read_leveldb(dir: &Path) -> Result<BTreeMap<String, String>, String> {
    use rusty_leveldb::{LdbIterator, Options, DB};

    let copy = std::env::temp_dir().join(format!("asoft-tpv-migrate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&copy);
    copy_dir(dir, &copy).map_err(|e| e.to_string())?;

    let result = (|| {
        let opts = Options {
            create_if_missing: false,
            ..Options::default()
        };
        let mut db = DB::open(&copy, opts).map_err(|e| e.to_string())?;
        let mut iter = db.new_iter().map_err(|e| e.to_string())?;
        let mut out = BTreeMap::new();
        let (mut k, mut v) = (Vec::new(), Vec::new());
        while iter.advance() {
            if iter.current(&mut k, &mut v) {
                if let Some((key, value)) = parse_entry(&k, &v) {
                    out.insert(key, value);
                }
            }
        }
        Ok(out)
    })();

    let _ = std::fs::remove_dir_all(&copy);
    result
}

/// Los ajustes que hay que llevar al TPV, en JSON, o `null` si no hay nada.
pub fn pending_json<R: Runtime>(app: &AppHandle<R>) -> String {
    if marker(app).map(|m| m.exists()).unwrap_or(true) {
        return "null".into();
    }
    let Some(dir) = electron_leveldb(app) else {
        return "null".into();
    };
    match read_leveldb(&dir) {
        Ok(values) if !values.is_empty() => {
            log_info!(
                "[migracion] se recuperan {} ajustes de la versión anterior",
                values.len()
            );
            serde_json::to_string(&values)
                .map(|s| s.replace('<', "\\u003c"))
                .unwrap_or_else(|_| "null".into())
        }
        Ok(_) => "null".into(),
        Err(e) => {
            log_warn!("[migracion] no se han podido leer los ajustes anteriores: {e}");
            "null".into()
        }
    }
}

pub fn mark_done<R: Runtime>(app: &AppHandle<R>) {
    if let Some(m) = marker(app) {
        if !m.exists() {
            if let Some(dir) = m.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(&m, b"1");
            log_info!("[migracion] ajustes de la versión anterior aplicados");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn latin1(s: &str) -> Vec<u8> {
        let mut v = vec![1u8];
        v.extend(s.bytes());
        v
    }

    fn utf16(s: &str) -> Vec<u8> {
        let mut v = vec![0u8];
        for u in s.encode_utf16() {
            v.extend(u.to_le_bytes());
        }
        v
    }

    fn key(origin: &str, k: Vec<u8>) -> Vec<u8> {
        let mut v = format!("_{origin}\0").into_bytes();
        v.extend(k);
        v
    }

    #[test]
    fn reads_chromium_local_storage() {
        let dir = std::env::temp_dir().join(format!("tpv-ldb-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        {
            let opts = rusty_leveldb::Options {
                create_if_missing: true,
                ..Default::default()
            };
            let mut db = rusty_leveldb::DB::open(&dir, opts).unwrap();
            db.put(b"VERSION", b"1").unwrap();
            db.put(&key(ORIGIN, latin1("printer")), &latin1("EPSON TM-T20"))
                .unwrap();
            db.put(&key(ORIGIN, latin1("ticketSize")), &latin1("80mm"))
                .unwrap();
            db.put(&key(ORIGIN, latin1("token")), &utf16("añadido€"))
                .unwrap();
            db.put(
                &key("https://otro.example", latin1("printer")),
                &latin1("X"),
            )
            .unwrap();
            db.flush().unwrap();
        }
        let values = read_leveldb(&dir).unwrap();
        assert_eq!(
            values.get("printer").map(String::as_str),
            Some("EPSON TM-T20")
        );
        assert_eq!(values.get("ticketSize").map(String::as_str), Some("80mm"));
        assert_eq!(values.get("token").map(String::as_str), Some("añadido€"));
        assert_eq!(values.len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
