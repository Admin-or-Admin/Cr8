//! Start menu entry: opens the window without flashing a console.
#![allow(non_snake_case)]
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    let bd = std::env::current_exe().unwrap().with_file_name(if cfg!(windows) { "bd.exe" } else { "bd" });
    let mut cmd = std::process::Command::new(bd);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000); // CREATE_NO_WINDOW
    #[allow(clippy::zombie_processes)] // this program ends right away
    cmd.arg("ui").spawn().expect("bd was not found next to this program");
}
