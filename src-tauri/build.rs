fn main() {
    // Los comandos propios se declaran en el manifiesto para que generen sus
    // permisos (`allow-<comando>`). Con manifiesto, cada ventana solo puede
    // llamar a lo que su capability le permite: la del TPV no ve el comando de
    // la ventana de impresión y la de impresión no ve nada más.
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "get_printers",
            "print_ticket",
            "print_page_ready",
            "retry_load",
            "report_load_error",
            "page_alive",
            "app_info",
            "main_log_get",
            "migration_done",
            "selftest_done",
            "updater_get_state",
            "updater_start",
            "updater_install",
            "updater_finish",
            "updater_check",
        ]),
    ))
    .expect("no se ha podido preparar la compilación de Tauri");
}
