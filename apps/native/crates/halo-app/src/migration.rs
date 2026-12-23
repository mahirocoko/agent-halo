use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path};

use halo_store::{LegacyImport, LegacyNativeFiles, MAX_RENDERER_EXPORT_BYTES};

const MAX_NATIVE_BYTES: usize = 64 * 1024;
const NATIVE_FILES: [&str; 3] = [
    "display-preference.json",
    "pet-window-state.json",
    "battery-sleep-preference.json",
];

pub(crate) struct LoadedExport {
    pub(crate) legacy: LegacyImport,
    pub(crate) notices: Vec<String>,
}

/// A single older export only authorizes that file. Additional typed files are
/// eligible only inside the explicitly selected private migration export bundle.
pub(crate) fn read_legacy(path: &Path) -> Result<LoadedExport, String> {
    if is_bundle_path(path) {
        read_bundle(path)
    } else if path.file_name().is_some_and(|name| name == "settings.json")
        && path.parent().is_some_and(is_bundle_path)
    {
        Err("Select the containing Agent Halo export folder to include its native settings.".into())
    } else {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|error| format!("Could not open the selected export: {error}"))?;
        let bytes = read_bounded(file, MAX_RENDERER_EXPORT_BYTES, false)
            .map_err(|error| format!("Could not read the selected export: {error}"))?;
        let legacy = LegacyImport::decode(&bytes, LegacyNativeFiles::default())
            .map_err(|error| error.to_string())?;
        Ok(LoadedExport {
            legacy,
            notices: Vec::new(),
        })
    }
}

fn is_bundle_path(path: &Path) -> bool {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return false;
    }
    let Some(suffix) = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("agent-halo-legacy-settings-"))
    else {
        return false;
    };
    let fields: Vec<_> = suffix.split('-').collect();
    fields.len() == 3
        && fields
            .iter()
            .all(|field| !field.is_empty() && field.bytes().all(|byte| byte.is_ascii_digit()))
}

fn read_bundle(bundle: &Path) -> Result<LoadedExport, String> {
    let parent = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(
            bundle
                .parent()
                .ok_or("The migration export directory has no parent")?,
        )
        .map_err(|error| format!("Could not open the export folder’s parent: {error}"))?;
    let bundle_name = bundle
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("Invalid migration export name")?;
    let directory = open_at(&parent, bundle_name, libc::O_DIRECTORY)
        .map_err(|error| format!("Could not open the selected export directory: {error}"))?;
    require_private(&directory).map_err(|error| format!("Unsafe export directory: {error}"))?;
    let primary = open_at(&directory, "settings.json", 0)
        .and_then(|file| read_bounded(file, MAX_RENDERER_EXPORT_BYTES, true))
        .map_err(|error| format!("settings.json: {error}"))?;
    let mut notices = Vec::new();
    let [display, pet, battery] = NATIVE_FILES.map(|name| match open_at(&directory, name, 0) {
        Ok(file) => match read_bounded(file, MAX_NATIVE_BYTES, true) {
            Ok(bytes) => Some(bytes),
            Err(error) => {
                notices.push(format!("{name}: {error}"));
                None
            }
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            notices.push(format!("{name}: {error}"));
            None
        }
    });
    let legacy = LegacyImport::decode(
        &primary,
        LegacyNativeFiles {
            display_preference: display.as_deref(),
            pet_position: pet.as_deref(),
            battery_sleep: battery.as_deref(),
        },
    )
    .map_err(|error| format!("settings.json: {error}"))?;
    Ok(LoadedExport { legacy, notices })
}

fn open_at(directory: &File, name: &str, flags: libc::c_int) -> io::Result<File> {
    let name = CString::new(name).map_err(io::Error::other)?;
    // SAFETY: The directory descriptor stays open, and CString supplies a terminated filename.
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC | flags,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a new descriptor now uniquely owned by the File.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn require_private(file: &File) -> io::Result<()> {
    let metadata = file.metadata()?;
    // SAFETY: geteuid neither takes arguments nor accesses a caller-owned pointer.
    if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "expected private owner-only storage",
        ));
    }
    Ok(())
}

fn read_bounded(file: File, limit: usize, private: bool) -> io::Result<Vec<u8>> {
    let metadata = file.metadata()?;
    if !metadata.is_file() || (private && metadata.nlink() != 1) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular export file with one link",
        ));
    }
    if private {
        require_private(&file)?;
    }
    if metadata.len() > limit as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file exceeds the supported size",
        ));
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file exceeds the supported size",
        ));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use halo_store::SettingKey;
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, symlink};

    use super::*;

    fn write(path: &Path, bytes: &[u8]) {
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(path)
            .unwrap()
            .write_all(bytes)
            .unwrap();
    }

    #[test]
    fn private_explicit_bundle_imports_named_native_files_and_rejects_symlinks() {
        let root = tempfile::tempdir().unwrap();
        let exports = root.path().join("migration-exports");
        let bundle = exports.join("agent-halo-legacy-settings-1760000000000-20-0");
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&bundle)
            .unwrap();
        write(
            &bundle.join("settings.json"),
            br#"{"schemaVersion":1,"values":{}}"#,
        );
        write(
            &bundle.join("display-preference.json"),
            br#"{"id":"macos:10","fingerprint":"fixture|800x600|2.000","name":"Fixture"}"#,
        );
        write(
            &bundle.join("battery-sleep-preference.json"),
            br#"{"armed":true,"thresholdPercent":17}"#,
        );
        symlink(
            bundle.join("display-preference.json"),
            bundle.join("pet-window-state.json"),
        )
        .unwrap();
        let imported = read_legacy(&bundle).unwrap();
        assert!(
            imported
                .legacy
                .values()
                .contains_key(&SettingKey::DisplayPreference)
        );
        assert_eq!(
            imported.legacy.values()[&SettingKey::BatterySleep]["thresholdPercent"],
            17
        );
        assert!(
            !imported
                .legacy
                .values()
                .contains_key(&SettingKey::PetPosition)
        );
        assert!(imported.notices[0].starts_with("pet-window-state.json:"));
    }

    #[test]
    fn moved_export_requires_folder_selection_to_read_native_siblings() {
        let root = tempfile::tempdir().unwrap();
        let exports = root.path().join("migration-exports");
        let name = "agent-halo-legacy-settings-1760000000001-20-0";
        let original = exports.join(name);
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&original)
            .unwrap();
        write(
            &original.join("settings.json"),
            br#"{"schemaVersion":1,"values":{}}"#,
        );
        write(
            &original.join("battery-sleep-preference.json"),
            br#"{"armed":false,"thresholdPercent":18}"#,
        );

        let destination = root.path().join("Downloads");
        std::fs::DirBuilder::new()
            .mode(0o755)
            .create(&destination)
            .unwrap();
        let moved = destination.join(name);
        std::fs::rename(&original, &moved).unwrap();
        let imported = read_legacy(&moved).unwrap();
        assert_eq!(
            imported.legacy.values()[&SettingKey::BatterySleep]["thresholdPercent"],
            18
        );
        let error = read_legacy(&moved.join("settings.json")).err().unwrap();
        assert!(
            error.contains("Select the containing Agent Halo export folder"),
            "{error}"
        );
    }

    #[test]
    fn old_single_file_does_not_read_optional_siblings() {
        let root = tempfile::tempdir().unwrap();
        let standalone = root.path().join("settings.json");
        write(&standalone, br#"{"schemaVersion":1,"values":{}}"#);
        write(
            &root.path().join("battery-sleep-preference.json"),
            br#"{"armed":true,"thresholdPercent":17}"#,
        );
        let imported = read_legacy(&standalone).unwrap();
        assert!(imported.legacy.values().is_empty());
        assert!(imported.notices.is_empty());
    }
}
