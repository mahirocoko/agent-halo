//! Blocking native backends for Agent Halo's Runtime, Services, and Usage panels.
//!
//! Call these APIs from a background worker. Keep the Runtime and Services
//! state alive across refreshes to preserve CPU baselines, protected agent
//! identities, and the short-lived Stop and Force kill capabilities.

mod cursor_usage_cache;
pub mod local_services;
pub mod runtime_usage;
pub mod usage;

/// Opens a user-selected Services URL or provider link with the system browser.
pub fn open_external_url(url: &str) -> Result<(), String> {
    let url = url.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("Only http(s) URLs can be opened".into());
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("/usr/bin/open")
            .arg(url)
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("Failed to open link: {error}"))
    }

    #[cfg(not(target_os = "macos"))]
    {
        Err("Opening links currently supports macOS only".into())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn opening_links_rejects_non_http_schemes() {
        for url in [
            "file:///fixture",
            " javascript:fixture ",
            "-a",
            "//example.invalid",
        ] {
            assert_eq!(
                super::open_external_url(url).unwrap_err(),
                "Only http(s) URLs can be opened"
            );
        }
    }
}
