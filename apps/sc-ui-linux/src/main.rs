#[cfg(target_os = "linux")]
mod panel;

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn main() -> gtk::glib::ExitCode {
    use gtk::prelude::*;
    if std::env::var_os("GSK_RENDERER").is_none() {
        // SAFETY: First operation in this single-threaded entry point, before GTK or IPC.
        unsafe {
            std::env::set_var("GSK_RENDERER", "cairo");
        }
    }
    let app = gtk::Application::builder()
        .application_id("org.syncclip.History")
        .build();
    app.connect_activate(panel::show);
    app.run()
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("sc-ui-linux requires Linux and GTK 4.");
}
