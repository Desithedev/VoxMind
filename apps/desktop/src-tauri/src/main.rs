#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Binary entrypoint for the Call Agent desktop application.

fn main() {
    if let Err(err) = call_agent_desktop_lib::run() {
        eprintln!("Call Agent failed to start: {err}");
        std::process::exit(1);
    }
}
