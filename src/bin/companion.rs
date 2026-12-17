#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(windows)]
#[path = "../desktop/mod.rs"]
mod desktop;

fn packaged_version() -> Option<&'static str> {
    option_env!("XIDENG_VERSION")
        .map(str::trim)
        .filter(|version| !version.is_empty())
}

fn print_version() -> bool {
    if !std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--version" || arg == "-V")
    {
        return false;
    }
    // A release GUI process has no console by default. Preserve any pipe
    // provided by the caller, including PowerShell's redirected output.
    #[cfg(all(windows, not(debug_assertions)))]
    {
        use std::os::windows::io::AsRawHandle;
        let output = std::io::stdout().as_raw_handle();
        if output.is_null() || output as isize == -1 {
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn AttachConsole(process_id: u32) -> i32;
            }
            // ATTACH_PARENT_PROCESS takes no pointers and fails harmlessly
            // if the caller has no console.
            unsafe { AttachConsole(u32::MAX) };
        }
    }
    println!(
        "Xideng {}",
        packaged_version().unwrap_or(env!("CARGO_PKG_VERSION"))
    );
    true
}

#[cfg(windows)]
fn main() -> eframe::Result {
    if print_version() {
        return Ok(());
    }
    desktop::run()
}

#[cfg(not(windows))]
fn main() {
    if !print_version() {
        eprintln!("The companion desktop client requires Windows.");
    }
}
