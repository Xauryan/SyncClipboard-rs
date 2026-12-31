#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
#[allow(unsafe_code)]
mod win;

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    win::run()
}

#[cfg(not(windows))]
fn main() {
    eprintln!("sc-ui-win requires a Windows desktop.");
}
