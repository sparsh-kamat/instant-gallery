// Hide the console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

slint::include_modules!();

fn main() -> anyhow::Result<()> {
    env_logger::init();
    let ui = AppWindow::new()?;
    ui.run()?;
    Ok(())
}
