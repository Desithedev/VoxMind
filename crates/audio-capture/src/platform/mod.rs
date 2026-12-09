//! Platform-specific audio capture backend implementations.

#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(target_os = "windows")]
#[doc(inline)]
pub use windows::WindowsWasapiBackend;
