// Sin consola detrás de la ventana del TPV en Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    asoft_tpv_lib::run()
}
