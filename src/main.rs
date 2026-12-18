#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod intent;
mod platform;
mod request;
mod sprite;
mod ui;

fn main() {
    if let Err(error) = ui::run() {
        platform::error_box(&error);
    }
}
