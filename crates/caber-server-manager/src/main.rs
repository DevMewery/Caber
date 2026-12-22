#![cfg_attr(
    all(windows, not(debug_assertions), feature = "gui"),
    windows_subsystem = "windows"
)]

use anyhow::Result;

mod backup;
mod cli;
mod control;
#[cfg(feature = "gui")]
mod gui;
mod network;
mod system;
use control::*;

fn main() -> Result<()> {
    #[cfg(feature = "gui")]
    if std::env::args_os().len() == 1 {
        return gui::run();
    }
    #[cfg(all(windows, not(debug_assertions), feature = "gui"))]
    {
        use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        // SAFETY: AttachConsole takes a process identifier, not a pointer.
        // No console is allocated if this was started by the registry at login.
        unsafe {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
    cli::run()
}
