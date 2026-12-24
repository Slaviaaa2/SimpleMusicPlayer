//! Window-system integration that Slint does not provide: accepting files
//! dropped from other applications, and raising the window on request.

#[cfg(target_os = "linux")]
mod wayland;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
pub use wayland::WaylandIntegration as WindowIntegration;
#[cfg(windows)]
pub use windows::WindowsIntegration as WindowIntegration;

#[cfg(not(any(windows, target_os = "linux")))]
pub struct WindowIntegration;

#[cfg(not(any(windows, target_os = "linux")))]
impl WindowIntegration {
    pub fn attach(_window: &slint::Window, _on_drop: impl Fn(Vec<String>) + Send + 'static) -> Result<Self, String> {
        Ok(Self)
    }

    pub fn activate(&self, _window: &slint::Window, _token: Option<&str>) {}
}
