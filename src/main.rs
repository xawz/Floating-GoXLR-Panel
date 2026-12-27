#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod audio;
mod brightness;
mod devices;
mod profile;
mod model;
mod render;
mod gesture;
mod feedback;
mod platform;
mod host;
mod login;
fn main(){if let Err(e)=host::run(){eprintln!("Floating GoXLR Panel: {e}");std::process::exit(1);}}
