#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if let Err(err) = barhub::app::run() {
        log::error!("barHub fatal error: {err}");
        #[cfg(debug_assertions)]
        eprintln!("barHub fatal error: {err}");
        std::process::exit(1);
    }
}
