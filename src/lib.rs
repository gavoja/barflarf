pub mod analysis;

#[cfg(any(target_os = "linux", target_os = "android"))]
mod audio;
#[cfg(any(target_os = "linux", target_os = "android"))]
mod storage;
#[cfg(any(target_os = "linux", target_os = "android"))]
mod ui;

#[cfg(target_os = "linux")]
mod desktop;
#[cfg(target_os = "linux")]
pub use desktop::run;

#[cfg(target_os = "android")]
mod android;

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    if let Err(error) = android::run(app) {
        eprintln!("Barflarf: {error:#}");
    }
}
