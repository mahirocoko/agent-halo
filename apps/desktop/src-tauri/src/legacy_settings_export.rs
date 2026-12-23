use std::{
    collections::BTreeMap,
    ffi::CString,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, ErrorKind, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{de::IgnoredAny, Deserialize, Serialize};
use serde_json::{Map, Value};
use tauri::Manager;

use crate::{
    battery_sleep::{BatterySleepPreference, BATTERY_SLEEP_PREFERENCE_FILE},
    DisplayPreference, DISPLAY_PREFERENCE_FILE,
};

const EXPORT_DIRECTORY: &str = "migration-exports";
const SETTINGS_FILENAME: &str = "settings.json";
const MAX_EXPORT_BYTES: usize = 8 * 1024 * 1024;
const MAX_NATIVE_BYTES: usize = 8 * 1024;
static NEXT_EXPORT: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ExportError {
    MainWindowRequired,
    InvalidExport,
    DestinationUnavailable,
    NameConflict,
    WriteFailed,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SavedExport {
    path: String,
    native_issues: Vec<NativeFileIssue>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
struct NativeFileIssue {
    filename: &'static str,
    kind: NativeIssueKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum NativeIssueKind {
    Invalid,
    UnsafeSource,
    Unreadable,
    TooLarge,
    UnrecognizedFields,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExportEnvelope {
    schema_version: u32,
    #[serde(rename = "values")]
    _values: BTreeMap<String, IgnoredAny>,
}

// The wire format matches the legacy Pet writer and halo-store's typed input.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PetPosition {
    schema_version: u8,
    display_id: String,
    display_fingerprint: String,
    x_ratio: f64,
    y_ratio: f64,
}

#[derive(Clone, Copy)]
enum NativePreference {
    Display,
    Pet,
    Battery,
}

const NATIVE_PREFERENCES: [NativePreference; 3] = [
    NativePreference::Display,
    NativePreference::Pet,
    NativePreference::Battery,
];

impl NativePreference {
    fn filename(self) -> &'static str {
        match self {
            Self::Display => DISPLAY_PREFERENCE_FILE,
            Self::Pet => "pet-window-state.json",
            Self::Battery => BATTERY_SLEEP_PREFERENCE_FILE,
        }
    }

    fn sanitize(self, bytes: &[u8]) -> Result<(Vec<u8>, bool), NativeIssueKind> {
        match self {
            Self::Display => sanitize_native(bytes, |value: &DisplayPreference| {
                valid_display_id(&value.id)
                    && valid_display_text(&value.fingerprint, 1)
                    && valid_display_text(&value.name, 0)
            }),
            Self::Pet => sanitize_native(bytes, |value: &PetPosition| {
                value.schema_version == 2
                    && valid_display_id(&value.display_id)
                    && valid_display_text(&value.display_fingerprint, 1)
                    && (0.0..=1.0).contains(&value.x_ratio)
                    && (0.0..=1.0).contains(&value.y_ratio)
            }),
            Self::Battery => sanitize_native::<BatterySleepPreference>(bytes, |_| true),
        }
    }
}

fn valid_display_id(id: &str) -> bool {
    match id.strip_prefix("macos:") {
        Some(number) => !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()),
        None => id.starts_with("monitor:") && bounded_text(id, 9, 2048),
    }
}

fn valid_display_text(text: &str, minimum: usize) -> bool {
    bounded_text(text, minimum, 1024)
}

fn bounded_text(text: &str, minimum: usize, maximum: usize) -> bool {
    (minimum..=maximum).contains(&text.len()) && !text.chars().any(char::is_control)
}

fn sanitize_native<T: for<'de> Deserialize<'de> + Serialize>(
    bytes: &[u8],
    valid: impl FnOnce(&T) -> bool,
) -> Result<(Vec<u8>, bool), NativeIssueKind> {
    let original: Map<String, Value> =
        serde_json::from_slice(bytes).map_err(|_| NativeIssueKind::Invalid)?;
    let value = serde_json::from_slice(bytes).map_err(|_| NativeIssueKind::Invalid)?;
    if !valid(&value) {
        return Err(NativeIssueKind::Invalid);
    }
    let sanitized = serde_json::to_value(value).map_err(|_| NativeIssueKind::Invalid)?;
    let removed_fields = original.keys().any(|key| sanitized.get(key).is_none());
    let bytes = serde_json::to_vec(&sanitized).map_err(|_| NativeIssueKind::Invalid)?;
    if bytes.len() > MAX_NATIVE_BYTES {
        return Err(NativeIssueKind::TooLarge);
    }
    Ok((bytes, removed_fields))
}

#[tauri::command]
pub(crate) async fn save_legacy_settings_export(
    webview: tauri::Webview,
    json: String,
) -> Result<SavedExport, ExportError> {
    if webview.label() != "main" {
        return Err(ExportError::MainWindowRequired);
    }
    let resolver = webview.app_handle().path();
    let app_directory = resolver
        .app_data_dir()
        .map_err(|_| ExportError::DestinationUnavailable)?;
    let config_directory = resolver.app_config_dir().ok();

    tauri::async_runtime::spawn_blocking(move || {
        save_export(&app_directory, config_directory.as_deref(), &json)
    })
    .await
    .map_err(|_| ExportError::WriteFailed)?
}

fn save_export(
    app_directory: &Path,
    config_directory: Option<&Path>,
    json: &str,
) -> Result<SavedExport, ExportError> {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let sequence = NEXT_EXPORT.fetch_add(1, Ordering::Relaxed);
    let name = format!(
        "agent-halo-legacy-settings-{timestamp}-{}-{sequence}",
        std::process::id()
    );
    save_named_export(app_directory, config_directory, &name, json)
}

fn save_named_export(
    app_directory: &Path,
    config_directory: Option<&Path>,
    name: &str,
    json: &str,
) -> Result<SavedExport, ExportError> {
    if json.len() > MAX_EXPORT_BYTES {
        return Err(ExportError::InvalidExport);
    }
    let envelope: ExportEnvelope =
        serde_json::from_str(json).map_err(|_| ExportError::InvalidExport)?;
    if envelope.schema_version != 1 {
        return Err(ExportError::InvalidExport);
    }

    ensure_export_directory(app_directory, true, 0o022)?;
    let directory = app_directory.join(EXPORT_DIRECTORY);
    ensure_export_directory(&directory, false, 0o077)?;

    let target = directory.join(name);
    let settings = target.join(SETTINGS_FILENAME);
    let path = settings
        .to_str()
        .ok_or(ExportError::DestinationUnavailable)?;
    let staging = directory.join(format!(".{name}.partial"));
    DirBuilder::new()
        .mode(0o700)
        .create(&staging)
        .map_err(publish_error)?;

    let published = write_export(&staging, config_directory, json).and_then(|native_issues| {
        publish_directory(&staging, &target)?;
        Ok(native_issues)
    });
    if published.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    Ok(SavedExport {
        path: path.to_owned(),
        native_issues: published?,
    })
}

fn write_export(
    staging: &Path,
    config_directory: Option<&Path>,
    json: &str,
) -> Result<Vec<NativeFileIssue>, ExportError> {
    let source = open_config_directory(config_directory);
    let mut issues = Vec::new();
    for preference in NATIVE_PREFERENCES {
        let filename = preference.filename();
        let read = match &source {
            Ok(Some(directory)) => read_native_preference(directory, filename),
            Ok(None) => continue,
            Err(kind) => Err(*kind),
        };
        match read.and_then(|bytes| bytes.map(|bytes| preference.sanitize(&bytes)).transpose()) {
            Ok(Some((bytes, removed_fields))) => {
                write_private_file(&staging.join(filename), &bytes)?;
                if removed_fields {
                    issues.push(NativeFileIssue {
                        filename,
                        kind: NativeIssueKind::UnrecognizedFields,
                    });
                }
            }
            Ok(None) => {}
            Err(kind) => issues.push(NativeFileIssue { filename, kind }),
        }
    }
    write_private_file(&staging.join(SETTINGS_FILENAME), json.as_bytes())?;
    Ok(issues)
}

fn open_config_directory(path: Option<&Path>) -> Result<Option<File>, NativeIssueKind> {
    let path = path.ok_or(NativeIssueKind::Unreadable)?;
    if !path.is_absolute() {
        return Err(NativeIssueKind::UnsafeSource);
    }
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path);
    let Some(directory) = optional_source(directory)? else {
        return Ok(None);
    };
    let metadata = directory
        .metadata()
        .map_err(|_| NativeIssueKind::Unreadable)?;
    if !metadata.is_dir() || !owned_with_safe_mode(&metadata, 0o022) {
        return Err(NativeIssueKind::UnsafeSource);
    }
    Ok(Some(directory))
}

fn read_native_preference(
    directory: &File,
    filename: &str,
) -> Result<Option<Vec<u8>>, NativeIssueKind> {
    let name = CString::new(filename).map_err(|_| NativeIssueKind::UnsafeSource)?;
    // Open only a fixed child of the validated directory. NONBLOCK avoids waiting on a FIFO.
    let descriptor = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    let opened = if descriptor < 0 {
        Err(io::Error::last_os_error())
    } else {
        // openat returned a new owned descriptor.
        Ok(unsafe { File::from_raw_fd(descriptor) })
    };
    let Some(file) = optional_source(opened)? else {
        return Ok(None);
    };
    let metadata = file.metadata().map_err(|_| NativeIssueKind::Unreadable)?;
    if !metadata.is_file() || !owned_with_safe_mode(&metadata, 0o022) {
        return Err(NativeIssueKind::UnsafeSource);
    }
    if metadata.len() > MAX_NATIVE_BYTES as u64 {
        return Err(NativeIssueKind::TooLarge);
    }
    let mut bytes = Vec::new();
    file.take(MAX_NATIVE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| NativeIssueKind::Unreadable)?;
    if bytes.len() > MAX_NATIVE_BYTES {
        return Err(NativeIssueKind::TooLarge);
    }
    Ok(Some(bytes))
}

fn optional_source(opened: io::Result<File>) -> Result<Option<File>, NativeIssueKind> {
    match opened {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) if matches!(error.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) => {
            Err(NativeIssueKind::UnsafeSource)
        }
        Err(_) => Err(NativeIssueKind::Unreadable),
    }
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), ExportError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(publish_error)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .and_then(|()| file.write_all(bytes))
        .and_then(|()| file.sync_all())
        .map_err(publish_error)
}

fn publish_directory(staging: &Path, target: &Path) -> Result<(), ExportError> {
    let from = CString::new(staging.as_os_str().as_bytes())
        .map_err(|_| ExportError::DestinationUnavailable)?;
    let to = CString::new(target.as_os_str().as_bytes())
        .map_err(|_| ExportError::DestinationUnavailable)?;
    // Publish the entire directory atomically and refuse even an empty existing destination.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) } != 0 {
        return Err(publish_error(io::Error::last_os_error()));
    }
    Ok(())
}

fn ensure_export_directory(
    path: &Path,
    recursive: bool,
    forbidden: u32,
) -> Result<(), ExportError> {
    if !path.is_absolute() {
        return Err(ExportError::DestinationUnavailable);
    }
    match DirBuilder::new()
        .recursive(recursive)
        .mode(0o700)
        .create(path)
    {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(_) => return Err(ExportError::DestinationUnavailable),
    }
    let metadata = fs::symlink_metadata(path).map_err(|_| ExportError::DestinationUnavailable)?;
    if !metadata.is_dir() || !owned_with_safe_mode(&metadata, forbidden) {
        return Err(ExportError::DestinationUnavailable);
    }
    Ok(())
}

fn owned_with_safe_mode(metadata: &fs::Metadata, forbidden: u32) -> bool {
    metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & forbidden == 0
}

fn publish_error(error: std::io::Error) -> ExportError {
    match error.kind() {
        ErrorKind::AlreadyExists => ExportError::NameConflict,
        _ => ExportError::WriteFailed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::fs::symlink, path::PathBuf};

    const FIXTURE: &str =
        include_str!("../../../native/crates/halo-store/tests/fixtures/renderer-export.json");

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let unique = NEXT_EXPORT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "agent-halo-test-legacy-export-{}-{unique}",
                std::process::id()
            ));
            DirBuilder::new().mode(0o700).create(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const DISPLAY: &str = DISPLAY_PREFERENCE_FILE;
    const PET: &str = "pet-window-state.json";
    const BATTERY: &str = BATTERY_SLEEP_PREFERENCE_FILE;

    #[test]
    fn saves_unchanged_renderer_and_typed_native_siblings_in_private_unique_bundles() {
        let root = TestDirectory::new();
        let app_directory = root.0.join("application-data");
        let config = root.0.join("legacy-config");
        fs::create_dir(&config).unwrap();
        let original_display = br#"{"id":"macos:123","fingerprint":"Fixture|1920x1080|1.000","private":"synthetic-secret"}"#;
        fs::write(config.join(DISPLAY), original_display).unwrap();
        fs::write(config.join(PET), br#"{"schemaVersion":2,"displayId":"macos:123","displayFingerprint":"Fixture|1920x1080|1.000","xRatio":0.4,"yRatio":1}"#).unwrap();
        fs::write(config.join(BATTERY), br#"{"armed":true}"#).unwrap();
        fs::write(config.join("unrelated.json"), "synthetic-secret").unwrap();

        let first = save_export(&app_directory, Some(&config), FIXTURE).unwrap();
        let second = save_export(&app_directory, Some(&config), FIXTURE).unwrap();
        let exports = app_directory.join(EXPORT_DIRECTORY);
        assert_ne!(first.path, second.path);
        assert_eq!(fs::metadata(&exports).unwrap().mode() & 0o777, 0o700);
        for result in [first, second] {
            assert_eq!(
                result.native_issues,
                vec![NativeFileIssue {
                    filename: DISPLAY,
                    kind: NativeIssueKind::UnrecognizedFields,
                }]
            );
            let renderer = PathBuf::from(result.path);
            let directory = renderer.parent().unwrap();
            assert_eq!(directory.parent(), Some(exports.as_path()));
            assert_eq!(fs::metadata(directory).unwrap().mode() & 0o777, 0o700);
            assert_eq!(renderer.file_name().unwrap(), SETTINGS_FILENAME);
            assert_eq!(fs::read(renderer.as_path()).unwrap(), FIXTURE.as_bytes());
            for filename in [SETTINGS_FILENAME, DISPLAY, PET, BATTERY] {
                assert_eq!(
                    fs::metadata(directory.join(filename)).unwrap().mode() & 0o777,
                    0o600
                );
            }
            assert_eq!(
                read_json(directory.join(DISPLAY)),
                serde_json::json!({
                    "id": "macos:123", "fingerprint": "Fixture|1920x1080|1.000", "name": ""
                })
            );
            assert_eq!(
                read_json(directory.join(PET)),
                serde_json::json!({
                    "schemaVersion": 2, "displayId": "macos:123", "displayFingerprint": "Fixture|1920x1080|1.000",
                    "xRatio": 0.4, "yRatio": 1.0
                })
            );
            assert_eq!(
                read_json(directory.join(BATTERY)),
                serde_json::json!({"armed":true,"thresholdPercent":10})
            );
            assert_eq!(fs::read_dir(directory).unwrap().count(), 4);
        }
        assert_eq!(fs::read_dir(exports).unwrap().count(), 2);
        assert_eq!(fs::read(config.join(DISPLAY)).unwrap(), original_display);
    }

    fn read_json(path: PathBuf) -> Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn unsafe_invalid_and_oversized_sources_are_reported_without_contents() {
        let root = TestDirectory::new();
        let config = root.0.join("legacy-config");
        fs::create_dir(&config).unwrap();
        let external = root.0.join("external-display.json");
        fs::write(
            &external,
            br#"{"id":"macos:123","fingerprint":"synthetic-private-source"}"#,
        )
        .unwrap();
        symlink(&external, config.join(DISPLAY)).unwrap();
        fs::write(config.join(PET), "x".repeat(MAX_NATIVE_BYTES + 1)).unwrap();
        fs::write(
            config.join(BATTERY),
            br#"{"armed":true,"thresholdPercent":10.0,"extra":"synthetic-private-value"}"#,
        )
        .unwrap();
        let result = save_export(&root.0, Some(&config), FIXTURE).unwrap();
        assert_eq!(
            serde_json::to_value(&result.native_issues).unwrap(),
            serde_json::json!([
                {"filename": DISPLAY, "kind": "unsafe-source"},
                {"filename": PET, "kind": "too-large"},
                {"filename": BATTERY, "kind": "invalid"}
            ])
        );
        assert_eq!(
            fs::read_dir(Path::new(&result.path).parent().unwrap())
                .unwrap()
                .count(),
            1
        );
    }

    #[test]
    fn missing_config_is_normal_and_a_symlinked_config_directory_is_reported() {
        let root = TestDirectory::new();
        let config = root.0.join("legacy-config");
        let absent = save_export(&root.0, Some(&config), FIXTURE).unwrap();
        assert!(absent.native_issues.is_empty());
        assert_eq!(fs::read(absent.path).unwrap(), FIXTURE.as_bytes());
        let external = root.0.join("other-directory");
        fs::create_dir(&external).unwrap();
        symlink(external, &config).unwrap();
        let unsafe_source = save_export(&root.0, Some(&config), FIXTURE).unwrap();
        assert_eq!(unsafe_source.native_issues.len(), 3);
        assert!(unsafe_source
            .native_issues
            .iter()
            .all(|issue| issue.kind == NativeIssueKind::UnsafeSource));
        assert_eq!(
            fs::read_dir(Path::new(&unsafe_source.path).parent().unwrap())
                .unwrap()
                .count(),
            1
        );
    }

    #[test]
    fn refuses_to_replace_an_existing_bundle_empty_directory_or_symlink() {
        let root = TestDirectory::new();
        let config = root.0.join("nonexistent-config");
        let first = save_named_export(&root.0, Some(&config), "fixture", FIXTURE).unwrap();
        let other_input = r#"{"schemaVersion":1,"values":{}}"#;
        assert_eq!(
            save_named_export(&root.0, Some(&config), "fixture", other_input),
            Err(ExportError::NameConflict)
        );
        assert_eq!(fs::read_to_string(&first.path).unwrap(), FIXTURE);

        let directory = root.0.join(EXPORT_DIRECTORY);
        let empty = directory.join("empty");
        fs::create_dir(&empty).unwrap();
        assert_eq!(
            save_named_export(&root.0, Some(&config), "empty", FIXTURE),
            Err(ExportError::NameConflict)
        );
        assert_eq!(fs::read_dir(empty).unwrap().count(), 0);

        let outside = root.0.join("outside");
        let link = directory.join("link");
        symlink(&outside, &link).unwrap();
        assert_eq!(
            save_named_export(&root.0, Some(&config), "link", FIXTURE),
            Err(ExportError::NameConflict)
        );
        assert_eq!(fs::read_link(link).unwrap(), outside);
        assert!(!outside.exists());
        assert_eq!(fs::read_dir(directory).unwrap().count(), 3);
    }

    #[test]
    fn rejects_nonprivate_or_symlinked_export_directory() {
        let root = TestDirectory::new();
        let config = root.0.join("nonexistent-config");
        let directory = root.0.join(EXPORT_DIRECTORY);
        let outside = root.0.join("outside");
        DirBuilder::new().mode(0o700).create(&outside).unwrap();
        symlink(&outside, &directory).unwrap();
        assert_eq!(
            save_export(&root.0, Some(&config), FIXTURE),
            Err(ExportError::DestinationUnavailable)
        );
        assert_eq!(fs::read_dir(outside).unwrap().count(), 0);

        fs::remove_file(&directory).unwrap();
        DirBuilder::new().mode(0o700).create(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            save_export(&root.0, Some(&config), FIXTURE),
            Err(ExportError::DestinationUnavailable)
        );
        assert_eq!(fs::read_dir(directory).unwrap().count(), 0);
    }

    #[test]
    fn invalid_or_oversized_renderer_export_leaves_no_files_and_returns_only_error_code() {
        let root = TestDirectory::new();
        let oversized = " ".repeat(MAX_EXPORT_BYTES + 1);
        for input in [
            "synthetic-private-value",
            r#"{"schemaVersion":2,"values":{}}"#,
            r#"{"schemaVersion":1,"values":[]}"#,
            r#"{"schemaVersion":1,"values":{},"extra":"synthetic-private-value"}"#,
            &oversized,
        ] {
            let error = save_export(&root.0, None, input).unwrap_err();
            assert_eq!(serde_json::to_value(error).unwrap(), "invalid-export");
        }
        assert_eq!(fs::read_dir(root.0.as_path()).unwrap().count(), 0);
    }
}
