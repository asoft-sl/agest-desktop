//! Actualización del TPV en Windows.
//!
//! Mismo contrato que la versión de Electron (`window.electron.updater`), para
//! que la pantalla de Ajustes del TPV web no cambie:
//!
//! - `start` descarga el instalador de la última release de GitHub a una
//!   carpeta temporal y va informando del avance (`downloading` → `downloaded`).
//! - `install` comprueba el instalador descargado y lo deja preparado
//!   (`applying` → `ready`). El instalador NSIS sustituye los ficheros del
//!   programa, así que no puede ejecutarse con el TPV abierto (Squirrel sí
//!   instalaba al lado): se ejecuta al reiniciar.
//! - `finish` cierra el TPV; un script espera a que el proceso termine, ejecuta
//!   el instalador en silencio y vuelve a abrir el TPV.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager, Runtime};

use crate::{log_error, log_info, log_warn};

const LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/asoft-sl/agest-desktop/releases/latest";
const CHECK_DELAY: Duration = Duration::from_secs(15);
const CHECK_INTERVAL: Duration = Duration::from_secs(30 * 60);
const PROGRESS_EMIT: Duration = Duration::from_millis(150);
const USER_AGENT: &str = "AsoftTPV-Updater";

const ALLOWED_HOSTS: &[&str] = &[
    "github.com",
    "www.github.com",
    "api.github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "codeload.github.com",
];

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdaterState {
    supported: bool,
    checked: bool,
    check_failed: bool,
    status: &'static str,
    current_version: String,
    next_version: Option<String>,
    tag: Option<String>,
    notes: String,
    percent: Option<u8>,
    received: u64,
    total: u64,
    installer_size: Option<u64>,
    installer_name: Option<String>,
    installer_ready: bool,
    error: Option<String>,
}

#[derive(Clone, Debug)]
struct Release {
    url: String,
    name: String,
    size: Option<u64>,
    tag: String,
    version: String,
    notes: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Saved {
    version: String,
    size: Option<u64>,
    phase: String,
    installer_path: Option<PathBuf>,
}

struct Inner {
    state: UpdaterState,
    latest: Option<Release>,
    busy: bool,
    checking: bool,
    last_emit: Option<Instant>,
}

pub struct Updater {
    inner: Mutex<Inner>,
}

impl Updater {
    pub fn new(version: &str) -> Self {
        Self {
            inner: Mutex::new(Inner {
                state: UpdaterState {
                    supported: is_supported(),
                    checked: false,
                    check_failed: false,
                    status: "idle",
                    current_version: version.to_string(),
                    next_version: None,
                    tag: None,
                    notes: String::new(),
                    percent: None,
                    received: 0,
                    total: 0,
                    installer_size: None,
                    installer_name: None,
                    installer_ready: false,
                    error: None,
                },
                latest: None,
                busy: false,
                checking: false,
                last_emit: None,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn is_supported() -> bool {
    cfg!(windows)
}

fn updater<R: Runtime>(app: &AppHandle<R>) -> tauri::State<'_, Updater> {
    app.state::<Updater>()
}

fn snapshot<R: Runtime>(app: &AppHandle<R>) -> UpdaterState {
    updater(app).lock().state.clone()
}

/// Cambia el estado y avisa a la página.
fn patch<R: Runtime>(app: &AppHandle<R>, f: impl FnOnce(&mut UpdaterState)) -> UpdaterState {
    let state = {
        let st = updater(app);
        let mut inner = st.lock();
        f(&mut inner.state);
        inner.last_emit = Some(Instant::now());
        inner.state.clone()
    };
    let _ = app.emit("updater:state", &state);
    state
}

fn version_parts(value: &str) -> [u64; 3] {
    let mut parts = value.trim_start_matches(['v', 'V']).split('.').map(|p| {
        p.chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .unwrap_or(0)
    });
    [
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    ]
}

pub fn is_newer(candidate: &str, installed: &str) -> bool {
    !candidate.is_empty() && version_parts(candidate) > version_parts(installed)
}

fn update_dir() -> PathBuf {
    std::env::temp_dir().join("asoft-tpv-update")
}

fn state_file<R: Runtime>(app: &AppHandle<R>) -> Option<PathBuf> {
    app.path()
        .app_data_dir()
        .ok()
        .map(|d| d.join("update-state.json"))
}

fn read_saved<R: Runtime>(app: &AppHandle<R>) -> Option<Saved> {
    let data = std::fs::read(state_file(app)?).ok()?;
    serde_json::from_slice(&data).ok()
}

fn write_saved<R: Runtime>(app: &AppHandle<R>, saved: &Saved) {
    let Some(file) = state_file(app) else { return };
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = file.with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::to_vec(saved).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(&tmp, &file);
    }
}

fn clear_saved<R: Runtime>(app: &AppHandle<R>) {
    if let Some(file) = state_file(app) {
        let _ = std::fs::remove_file(file);
    }
}

fn installer_file_name(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("AsoftTPV-Setup.exe")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._ -".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect::<String>();
    if base.to_ascii_lowercase().ends_with(".exe") {
        base
    } else {
        "AsoftTPV-Setup.exe".into()
    }
}

fn remove_temp_installers(keep: Option<&str>) {
    let Ok(entries) = std::fs::read_dir(update_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(keep) = keep {
            if name == keep || name == format!("{keep}.part") {
                continue;
            }
        }
        if name.ends_with(".exe") || name.ends_with(".part") || name == "relaunch.cmd" {
            if let Err(e) = std::fs::remove_file(entry.path()) {
                log_warn!("[updater] no se pudo borrar el temporal {name}: {e}");
            }
        }
    }
}

/// Un exe descargado lleva la marca de zona y SmartScreen podría plantar un
/// diálogo encima de la caja. Quitarla no firma nada, pero evita el aviso.
fn clear_mark_of_the_web(path: &Path) {
    if cfg!(windows) {
        let mut ads = path.as_os_str().to_owned();
        ads.push(":Zone.Identifier");
        let _ = std::fs::remove_file(PathBuf::from(ads));
    }
}

fn pick_installer(release: &Value) -> Option<Release> {
    let assets = release.get("assets")?.as_array()?;
    let exes: Vec<&Value> = assets
        .iter()
        .filter(|a| {
            a.get("name")
                .and_then(Value::as_str)
                .map(|n| n.to_ascii_lowercase().ends_with(".exe"))
                .unwrap_or(false)
        })
        .collect();
    let setup = exes
        .iter()
        .find(|a| {
            a.get("name")
                .and_then(Value::as_str)
                .map(|n| n.to_ascii_lowercase().contains("setup"))
                .unwrap_or(false)
        })
        .or_else(|| exes.first())?;

    let url = url::Url::parse(setup.get("browser_download_url")?.as_str()?).ok()?;
    if url.scheme() != "https" || !ALLOWED_HOSTS.contains(&url.host_str().unwrap_or("")) {
        return None;
    }
    let tag = release
        .get("tag_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Some(Release {
        url: url.to_string(),
        name: setup
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        size: setup.get("size").and_then(Value::as_u64).filter(|s| *s > 0),
        version: tag.trim_start_matches(['v', 'V']).to_string(),
        notes: release
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        tag,
    })
}

#[derive(Debug)]
enum FetchError {
    NoReleases,
    Unreachable(String),
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())
}

async fn fetch_latest() -> Result<Value, FetchError> {
    let client = client().map_err(FetchError::Unreachable)?;
    let response = client
        .get(LATEST_RELEASE_URL)
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|_| {
            FetchError::Unreachable("No se ha podido comprobar la última versión".into())
        })?;
    match response.status().as_u16() {
        404 => Err(FetchError::NoReleases),
        200 => response
            .json()
            .await
            .map_err(|e| FetchError::Unreachable(e.to_string())),
        403 => Err(FetchError::Unreachable(
            "GitHub no ha podido comprobar las versiones".into(),
        )),
        _ => Err(FetchError::Unreachable(
            "No se ha podido comprobar la última versión".into(),
        )),
    }
}

enum SavedPhase {
    Applied,
    Downloaded(PathBuf),
}

fn saved_installer<R: Runtime>(app: &AppHandle<R>, release: &Release) -> Option<SavedPhase> {
    let saved = read_saved(app)?;
    if saved.version != release.version {
        return None;
    }
    if saved.phase == "applied" {
        return Some(SavedPhase::Applied);
    }
    let path = saved.installer_path?;
    let len = std::fs::metadata(&path).ok()?.len();
    if saved.size.map(|s| s == len).unwrap_or(true) {
        Some(SavedPhase::Downloaded(path))
    } else {
        None
    }
}

fn remember(state: &mut UpdaterState, release: &Release, version: &str) {
    state.next_version = Some(release.version.clone());
    state.tag = Some(release.tag.clone());
    state.notes = release.notes.clone();
    state.installer_size = release.size;
    state.installer_name = Some(release.name.clone());
    state.total = release.size.unwrap_or(0);
    state.check_failed = false;
    state.checked = true;
    state.current_version = version.to_string();
}

fn pending<R: Runtime>(app: &AppHandle<R>, release: &Option<Release>) -> Option<Release> {
    release
        .as_ref()
        .filter(|r| is_newer(&r.version, &app.package_info().version.to_string()))
        .cloned()
}

async fn load_latest<R: Runtime>(app: &AppHandle<R>) -> Result<Option<Release>, FetchError> {
    let release = pick_installer(&fetch_latest().await?);
    let release = pending(app, &release);
    updater(app).lock().latest = release.clone();
    Ok(release)
}

fn current_version<R: Runtime>(app: &AppHandle<R>) -> String {
    app.package_info().version.to_string()
}

pub async fn check<R: Runtime>(app: AppHandle<R>) {
    {
        let st = updater(&app);
        let mut inner = st.lock();
        if !is_supported()
            || inner.checking
            || inner.busy
            || matches!(
                inner.state.status,
                "downloading" | "downloaded" | "applying" | "ready" | "error"
            )
        {
            return;
        }
        inner.checking = true;
    }

    let version = current_version(&app);
    match load_latest(&app).await {
        Err(FetchError::NoReleases) => {
            patch(&app, |s| {
                s.checked = true;
                s.check_failed = false;
                s.status = "idle";
            });
        }
        Err(FetchError::Unreachable(e)) => {
            log_warn!("[updater] no se pudo comprobar la versión: {e}");
            patch(&app, |s| {
                if s.status == "idle" {
                    s.checked = true;
                    s.check_failed = true;
                }
            });
        }
        Ok(None) => {
            clear_saved(&app);
            remove_temp_installers(None);
            patch(&app, |s| {
                s.checked = true;
                s.check_failed = false;
                s.status = "idle";
                s.next_version = None;
                s.tag = None;
                s.notes.clear();
                s.installer_size = None;
                s.installer_name = None;
                s.installer_ready = false;
                s.percent = None;
                s.error = None;
                s.current_version = version.clone();
            });
        }
        Ok(Some(release)) => match saved_installer(&app, &release) {
            Some(SavedPhase::Applied) | Some(SavedPhase::Downloaded(_)) => {
                patch(&app, |s| {
                    remember(s, &release, &version);
                    s.status = "downloaded";
                    s.percent = Some(100);
                    s.received = release.size.unwrap_or(0);
                    s.error = None;
                    s.installer_ready = true;
                });
            }
            None => {
                clear_saved(&app);
                patch(&app, |s| {
                    remember(s, &release, &version);
                    s.status = "available";
                    s.percent = None;
                    s.error = None;
                    s.received = 0;
                    s.installer_ready = false;
                });
            }
        },
    }
    updater(&app).lock().checking = false;
}

fn report_progress<R: Runtime>(app: &AppHandle<R>, received: u64, total: u64) {
    let percent = (total > 0).then(|| ((received * 100) / total).min(99) as u8);
    let emit = {
        let st = updater(app);
        let mut inner = st.lock();
        inner.state.received = received;
        inner.state.total = total;
        inner.state.percent = percent;
        inner.state.status = "downloading";
        let due = inner
            .last_emit
            .map(|t| t.elapsed() >= PROGRESS_EMIT)
            .unwrap_or(true);
        due || percent == Some(99)
    };
    if emit {
        patch(app, |_| {});
    }
}

async fn download<R: Runtime>(app: &AppHandle<R>, release: &Release) -> Result<PathBuf, String> {
    use tokio::io::AsyncWriteExt;

    let generic = || "No se ha podido descargar la actualización".to_string();
    let file_name = installer_file_name(&release.name);
    let dir = update_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    remove_temp_installers(Some(&file_name));

    let final_path = dir.join(&file_name);
    let part_path = dir.join(format!("{file_name}.part"));
    let _ = std::fs::remove_file(&part_path);

    let result = async {
        let mut response = client()?
            .get(&release.url)
            .header("Accept", "application/octet-stream")
            .send()
            .await
            .map_err(|_| generic())?;
        if !response.status().is_success() {
            return Err(generic());
        }
        let total = response.content_length().or(release.size).unwrap_or(0);
        let mut file = tokio::fs::File::create(&part_path)
            .await
            .map_err(|e| e.to_string())?;
        let mut received = 0u64;
        loop {
            // Una descarga parada un minuto se da por perdida.
            let chunk = tokio::time::timeout(Duration::from_secs(60), response.chunk())
                .await
                .map_err(|_| generic())?
                .map_err(|_| generic())?;
            let Some(chunk) = chunk else { break };
            file.write_all(&chunk).await.map_err(|e| e.to_string())?;
            received += chunk.len() as u64;
            report_progress(app, received, total);
        }
        file.flush().await.map_err(|e| e.to_string())?;
        drop(file);
        if received == 0 || release.size.map(|s| s != received).unwrap_or(false) {
            return Err("La descarga no ha llegado entera".to_string());
        }
        std::fs::rename(&part_path, &final_path).map_err(|e| e.to_string())?;
        clear_mark_of_the_web(&final_path);
        Ok(final_path.clone())
    }
    .await;

    if result.is_err() {
        let _ = std::fs::remove_file(&part_path);
    }
    result
}

fn mark_downloaded<R: Runtime>(app: &AppHandle<R>, release: &Release, path: &Path) {
    let received = std::fs::metadata(path)
        .map(|m| m.len())
        .unwrap_or(release.size.unwrap_or(0));
    write_saved(
        app,
        &Saved {
            version: release.version.clone(),
            size: release.size,
            phase: "downloaded".into(),
            installer_path: Some(path.to_path_buf()),
        },
    );
    let version = current_version(app);
    patch(app, |s| {
        remember(s, release, &version);
        s.status = "downloaded";
        s.percent = Some(100);
        s.received = received;
        s.total = release.size.unwrap_or(received);
        s.error = None;
        s.installer_ready = true;
    });
    log_info!(
        "[updater] descarga lista {} {}",
        release.version,
        path.display()
    );
}

fn fail<R: Runtime>(app: &AppHandle<R>, message: String) {
    log_error!("[updater] {message}");
    let latest = updater(app).lock().latest.clone();
    let ready = latest
        .map(|r| matches!(saved_installer(app, &r), Some(SavedPhase::Downloaded(_))))
        .unwrap_or(false);
    patch(app, |s| {
        s.status = "error";
        s.error = Some(message);
        s.percent = None;
        s.installer_ready = ready;
    });
}

pub fn begin_update<R: Runtime>(app: &AppHandle<R>) -> UpdaterState {
    if !is_supported() {
        return snapshot(app);
    }
    let latest = {
        let st = updater(app);
        let mut inner = st.lock();
        if inner.busy
            || matches!(
                inner.state.status,
                "downloading" | "downloaded" | "applying" | "ready"
            )
        {
            return inner.state.clone();
        }
        inner.busy = true;
        inner.latest.clone()
    };

    // La página pinta la barra en cuanto vuelve la llamada: el estado cambia
    // antes de esperar a GitHub.
    if let Some(release) = pending(app, &latest) {
        let version = current_version(app);
        patch(app, |s| {
            remember(s, &release, &version);
            s.status = "downloading";
            s.percent = Some(0);
            s.received = 0;
            s.error = None;
            s.installer_ready = false;
        });
    }

    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let app = handle;
        let result: Result<(), String> = async {
            let mut latest = pending(&app, &updater(&app).lock().latest.clone());
            if latest.is_none() {
                latest = match load_latest(&app).await {
                    Ok(r) => r,
                    Err(FetchError::Unreachable(e)) => {
                        log_warn!("[updater] no se pudo comprobar la versión: {e}");
                        None
                    }
                    Err(FetchError::NoReleases) => None,
                };
            }
            let Some(release) = latest else {
                patch(&app, |s| {
                    s.checked = true;
                    s.check_failed = false;
                    s.status = "idle";
                    s.error = None;
                });
                return Ok(());
            };
            if let Some(SavedPhase::Downloaded(path)) = saved_installer(&app, &release) {
                mark_downloaded(&app, &release, &path);
                return Ok(());
            }
            let version = current_version(&app);
            patch(&app, |s| {
                remember(s, &release, &version);
                s.status = "downloading";
                s.percent = Some(0);
                s.received = 0;
                s.error = None;
                s.installer_ready = false;
            });
            let path = download(&app, &release).await?;
            mark_downloaded(&app, &release, &path);
            Ok(())
        }
        .await;
        if let Err(e) = result {
            fail(&app, e);
        }
        updater(&app).lock().busy = false;
    });

    snapshot(app)
}

pub fn install<R: Runtime>(app: &AppHandle<R>) -> UpdaterState {
    if !is_supported() {
        return snapshot(app);
    }
    let latest = {
        let st = updater(app);
        let inner = st.lock();
        if inner.busy || matches!(inner.state.status, "downloading" | "applying" | "ready") {
            return inner.state.clone();
        }
        inner.latest.clone()
    };

    let saved = latest.as_ref().and_then(|r| saved_installer(app, r));
    let (release, path) = match (latest, saved) {
        (Some(r), Some(SavedPhase::Downloaded(p))) => (r, p),
        (Some(r), Some(SavedPhase::Applied)) => {
            // Ya estaba preparada: se queda lista para reiniciar.
            let version = current_version(app);
            return patch(app, |s| {
                remember(s, &r, &version);
                s.status = "ready";
                s.error = None;
            });
        }
        _ => {
            patch(app, |s| {
                if matches!(s.status, "downloaded" | "error") {
                    s.status = "available";
                }
                s.installer_ready = false;
                s.error = None;
            });
            return begin_update(app);
        }
    };

    let version = current_version(app);
    patch(app, |s| {
        remember(s, &release, &version);
        s.status = "applying";
        s.percent = None;
        s.error = None;
        s.installer_ready = true;
    });

    // El instalador ya está entero (lo comprueba saved_installer). Se marca
    // como preparado: se ejecuta en `finish`, con el TPV ya cerrado.
    write_saved(
        app,
        &Saved {
            version: release.version.clone(),
            size: release.size,
            phase: "applied".into(),
            installer_path: Some(path),
        },
    );
    log_info!("[updater] lista para reiniciar {}", release.version);
    patch(app, |s| {
        s.status = "ready";
        s.percent = None;
        s.error = None;
        s.installer_ready = false;
    })
}

#[derive(Serialize)]
pub struct FinishResult {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[cfg(windows)]
fn launch_installer_after_exit(installer: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let quote = |p: &Path| format!("\"{}\"", p.display().to_string().replace('"', ""));
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let pid = std::process::id();
    let script_path = update_dir().join("relaunch.cmd");
    // Espera a que este proceso termine, instala en silencio y vuelve a abrir
    // el TPV. Si el instalador ya lo hubiera abierto, la instancia única hace
    // que el segundo arranque solo enfoque al primero.
    let script = [
        "@echo off".to_string(),
        "setlocal".to_string(),
        ":wait".to_string(),
        format!("tasklist /FI \"PID eq {pid}\" | find \"{pid}\" >nul"),
        "if not errorlevel 1 (".to_string(),
        "  ping -n 2 127.0.0.1 >nul".to_string(),
        "  goto wait".to_string(),
        ")".to_string(),
        format!("start \"\" /wait {} /S", quote(installer)),
        format!("start \"\" {}", quote(&exe)),
        "endlocal".to_string(),
        String::new(),
    ]
    .join("\r\n");

    std::fs::create_dir_all(update_dir()).map_err(|e| e.to_string())?;
    std::fs::write(&script_path, script).map_err(|e| e.to_string())?;
    std::process::Command::new("cmd.exe")
        .args(["/d", "/c", "start", "", "/min"])
        .arg(&script_path)
        .creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn launch_installer_after_exit(_installer: &Path) -> Result<(), String> {
    Err("No disponible en este sistema".into())
}

pub fn finish<R: Runtime>(app: &AppHandle<R>) -> FinishResult {
    if snapshot(app).status != "ready" {
        return FinishResult {
            ok: false,
            error: Some("La actualización todavía no está lista".into()),
        };
    }
    let installer = read_saved(app)
        .and_then(|s| s.installer_path)
        .filter(|p| p.exists());
    let Some(installer) = installer else {
        let error = "No se encuentra el instalador descargado".to_string();
        patch(app, |s| {
            s.status = "error";
            s.error = Some(error.clone());
        });
        return FinishResult {
            ok: false,
            error: Some(error),
        };
    };

    if let Err(e) = launch_installer_after_exit(&installer) {
        let error = "No se ha podido preparar el reinicio".to_string();
        log_error!("[updater] {error}: {e}");
        patch(app, |s| {
            s.status = "error";
            s.error = Some(error.clone());
        });
        return FinishResult {
            ok: false,
            error: Some(error),
        };
    }

    // La versión nueva arranca con el estado limpio.
    clear_saved(app);
    log_info!("[updater] el usuario termina la instalación; se cierra el TPV");
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        // Deja que la respuesta llegue a la página antes de salir.
        tokio::time::sleep(Duration::from_millis(300)).await;
        handle.exit(0);
    });
    FinishResult {
        ok: true,
        error: None,
    }
}

pub fn start<R: Runtime>(app: &AppHandle<R>) {
    if !is_supported() {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(CHECK_DELAY).await;
        loop {
            check(app.clone()).await;
            tokio::time::sleep(CHECK_INTERVAL).await;
        }
    });
}

#[tauri::command]
pub fn updater_get_state<R: Runtime>(app: AppHandle<R>) -> UpdaterState {
    snapshot(&app)
}

#[tauri::command]
pub fn updater_start<R: Runtime>(app: AppHandle<R>) -> UpdaterState {
    begin_update(&app)
}

#[tauri::command]
pub fn updater_install<R: Runtime>(app: AppHandle<R>) -> UpdaterState {
    install(&app)
}

#[tauri::command]
pub fn updater_finish<R: Runtime>(app: AppHandle<R>) -> FinishResult {
    finish(&app)
}

#[tauri::command]
pub fn updater_check<R: Runtime>(app: AppHandle<R>) -> UpdaterState {
    {
        let st = updater(&app);
        let mut inner = st.lock();
        if matches!(
            inner.state.status,
            "downloading" | "downloaded" | "applying" | "ready"
        ) {
            return inner.state.clone();
        }
        if inner.state.status == "error" {
            inner.state.status = "idle";
        }
        inner.state.check_failed = false;
    }
    tauri::async_runtime::spawn(check(app.clone()));
    snapshot(&app)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(is_newer("v2.0.1", "2.0.0"));
        assert!(is_newer("2.1", "2.0.9"));
        assert!(!is_newer("v2.0.0", "2.0.0"));
        assert!(!is_newer("1.1.8", "2.0.0"));
        assert!(!is_newer("", "2.0.0"));
    }

    #[test]
    fn picks_setup_from_github() {
        let release = serde_json::json!({
            "tag_name": "v2.0.1",
            "body": "notas",
            "assets": [
                {"name": "latest.json", "browser_download_url": "https://github.com/a/b/latest.json", "size": 10},
                {"name": "Asoft TPV_2.0.1_x64-setup.exe", "browser_download_url": "https://github.com/asoft-sl/agest-desktop/releases/download/v2.0.1/Asoft.TPV_2.0.1_x64-setup.exe", "size": 4000000}
            ]
        });
        let r = pick_installer(&release).unwrap();
        assert_eq!(r.version, "2.0.1");
        assert_eq!(r.size, Some(4_000_000));
        assert!(r.name.ends_with("setup.exe"));

        let evil = serde_json::json!({
            "tag_name": "v9", "assets": [{"name": "x-setup.exe", "browser_download_url": "https://evil.example/x.exe"}]
        });
        assert!(pick_installer(&evil).is_none());
    }

    #[test]
    fn sanitizes_installer_name() {
        assert_eq!(
            installer_file_name("Asoft TPV_2.0.1_x64-setup.exe"),
            "Asoft TPV_2.0.1_x64-setup.exe"
        );
        assert_eq!(installer_file_name("../../x.bat"), "AsoftTPV-Setup.exe");
        assert_eq!(installer_file_name("a$b.exe"), "a_b.exe");
    }
}
