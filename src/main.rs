#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod cred;
mod gemini;
mod hotkey;
mod insertion;
mod intent;
mod platform;
mod request;
mod settings;
mod speech;
mod sprite;
mod tts;
mod ui;
mod wake;

fn main() {
    if let Err(error) = ui::run() {
        platform::error_box(&error);
    }
}
