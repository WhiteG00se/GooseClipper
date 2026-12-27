#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod export;
mod ffmpeg;
mod filters;
mod media;
mod player;
mod start_menu;
mod timeline;
mod ui;

use std::path::PathBuf;

use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
use windows::core::{HSTRING, w};

const OFFSCREEN_ARG: &str = "--offscreen";

fn main() {
    let (flags, files): (Vec<_>, Vec<_>) = std::env::args_os().skip(1).partition(|a| a == OFFSCREEN_ARG);
    let offscreen = !flags.is_empty();
    let files = files.into_iter().map(PathBuf::from).collect();
    if let Err(err) = ui::run(files, offscreen) {
        if offscreen {
            eprintln!("Goose Clipper error: {err}");
        } else {
            let body = HSTRING::from(format!("Failed to start:\n\n{err}"));
            unsafe {
                MessageBoxW(None, &body, w!("Goose Clipper"), MB_OK | MB_ICONERROR);
            }
        }
        std::process::exit(1);
    }
}
