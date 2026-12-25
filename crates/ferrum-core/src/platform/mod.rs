use anyhow::Result;

#[cfg(windows)]
mod windows;
#[cfg(target_os = "macos")]
mod macos;

/// Platform abstraction for system proxy, autostart & elevation (Windows & macOS).
pub trait PlatformBridge: Send + Sync {
    fn set_system_proxy(&self, enable: bool, host: &str, port: u16) -> Result<()>;
    fn set_autostart(&self, enable: bool, app_name: &str) -> Result<()>;
    fn is_elevated(&self) -> bool {
        false
    }
    fn relaunch_as_admin(&self) -> Result<()> {
        Ok(())
    }
    fn is_system_dark_mode(&self) -> bool {
        false
    }
}

pub fn current_platform() -> Box<dyn PlatformBridge> {
    #[cfg(windows)]
    {
        Box::new(windows::WindowsPlatform)
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(macos::MacosPlatform)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Box::new(NoopPlatform)
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
struct NoopPlatform;

#[cfg(not(any(windows, target_os = "macos")))]
impl PlatformBridge for NoopPlatform {
    fn set_system_proxy(&self, _enable: bool, _host: &str, _port: u16) -> Result<()> {
        Ok(())
    }
    fn set_autostart(&self, _enable: bool, _app_name: &str) -> Result<()> {
        Ok(())
    }
}
