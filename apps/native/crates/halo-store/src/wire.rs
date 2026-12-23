use crate::{Error, SessionTombstones, SettingKey, Settings, schema, session_tombstones};
use serde::{
    Deserialize, Deserializer,
    de::{self, MapAccess, Visitor},
};
use serde_json::{Map, Value, value::RawValue};
use std::{collections::BTreeMap, fmt};

pub const SCHEMA_VERSION: u32 = 1;
pub const MAX_RENDERER_EXPORT_BYTES: usize = 8 * 1024 * 1024;
const MAX_NATIVE_FILE_BYTES: usize = 8 * 1024;
const MAX_VALUE_DEPTH: usize = 32;

fn decode<T: for<'de> Deserialize<'de>>(bytes: &[u8], maximum_bytes: usize) -> Result<T, Error> {
    if bytes.len() > maximum_bytes {
        return Err(Error::TooLarge);
    }
    // Parser errors may contain the input. Keep data out of surfaced errors.
    serde_json::from_slice(bytes).map_err(|_| Error::InvalidDocument)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RendererExport {
    schema_version: u32,
    #[serde(deserialize_with = "deserialize_settings")]
    values: Settings,
}

/// Only these three legacy config files are accepted. The caller supplies bytes
/// from the old application's config directory, if authorized and available.
#[derive(Default)]
pub struct LegacyNativeFiles<'a> {
    pub display_preference: Option<&'a [u8]>,
    pub pet_position: Option<&'a [u8]>,
    pub battery_sleep: Option<&'a [u8]>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NativeFileIssueKind {
    Invalid,
    TooLarge,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NativeFileIssue {
    pub key: SettingKey,
    pub kind: NativeFileIssueKind,
}

/// A validated, read-only view of the settings eligible for migration.
pub struct LegacyImport {
    pub(crate) values: Settings,
    pub(crate) issues: Vec<NativeFileIssue>,
}

impl LegacyImport {
    pub fn decode(
        renderer_export: &[u8],
        native_files: LegacyNativeFiles<'_>,
    ) -> Result<Self, Error> {
        let export: RendererExport = decode(renderer_export, MAX_RENDERER_EXPORT_BYTES)?;
        if export.schema_version != SCHEMA_VERSION {
            return Err(Error::UnsupportedVersion(export.schema_version));
        }
        let mut values = export.values;
        for (key, value) in &values {
            if key.is_native_file() || !schema::valid(*key, value) {
                return Err(Error::InvalidSetting(*key));
            }
        }

        use SettingKey::*;
        let mut issues = Vec::new();
        for (key, bytes) in [
            (DisplayPreference, native_files.display_preference),
            (PetPosition, native_files.pet_position),
            (BatterySleep, native_files.battery_sleep),
        ] {
            let Some(bytes) = bytes else { continue };
            match decode_native_file(key, bytes) {
                Ok(value) => {
                    values.insert(key, value);
                }
                Err(kind) => issues.push(NativeFileIssue { key, kind }),
            }
        }
        Ok(Self { values, issues })
    }

    pub fn values(&self) -> &Settings {
        &self.values
    }

    pub fn native_file_issues(&self) -> &[NativeFileIssue] {
        &self.issues
    }
}

fn decode_native_file(key: SettingKey, bytes: &[u8]) -> Result<Value, NativeFileIssueKind> {
    use NativeFileIssueKind::{Invalid, TooLarge};

    let StrictValue(mut value) =
        decode(bytes, MAX_NATIVE_FILE_BYTES).map_err(|error| match error {
            Error::TooLarge => TooLarge,
            _ => Invalid,
        })?;
    let object = value.as_object_mut().ok_or(Invalid)?;
    match key {
        SettingKey::DisplayPreference => {
            object.entry("name").or_insert(Value::String(String::new()));
        }
        SettingKey::BatterySleep => {
            object.entry("thresholdPercent").or_insert(Value::from(10));
        }
        _ => {}
    }
    schema::valid(key, &value).then_some(value).ok_or(Invalid)
}

pub(crate) fn deserialize_settings<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Settings, D::Error> {
    struct SettingsVisitor;

    impl<'de> Visitor<'de> for SettingsVisitor {
        type Value = Settings;

        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("an object of unique settings")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut access: M) -> Result<Settings, M::Error> {
            let mut settings = BTreeMap::new();
            while let Some((key, StrictValue(value))) = access.next_entry()? {
                if settings.insert(key, value).is_some() {
                    return Err(de::Error::custom("duplicate setting"));
                }
            }
            Ok(settings)
        }
    }

    deserializer.deserialize_map(SettingsVisitor)
}

pub(crate) fn deserialize_tombstones<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<SessionTombstones, D::Error> {
    let StrictValue(value) = StrictValue::deserialize(deserializer)?;
    if !schema::valid(SettingKey::DeletedSessions, &value) {
        return Err(de::Error::custom("invalid session deletion cutoffs"));
    }
    Ok(session_tombstones(Some(&value)))
}

struct StrictValue(Value);

impl<'de> Deserialize<'de> for StrictValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Box::<RawValue>::deserialize(deserializer)?;
        parse_value(&raw, 0)
            .map(StrictValue)
            .map_err(de::Error::custom)
    }
}

fn parse_value(raw: &RawValue, depth: usize) -> serde_json::Result<Value> {
    if depth > MAX_VALUE_DEPTH {
        return Err(de::Error::custom("setting is nested too deeply"));
    }

    // With arbitrary_precision, deserialize_any presents some numbers as maps.
    // Use the original JSON token so an object cannot impersonate a number.
    let source = raw.get();
    match source.as_bytes().first() {
        Some(b'{') => {
            serde_json::Deserializer::from_str(source).deserialize_map(ObjectVisitor { depth })
        }
        Some(b'[') => serde_json::from_str::<Vec<&RawValue>>(source)?
            .into_iter()
            .map(|element| parse_value(element, depth + 1))
            .collect::<serde_json::Result<Vec<_>>>()
            .map(Value::Array),
        _ => {
            let value: Value = serde_json::from_str(source)?;
            if value.is_number() && value.as_f64().is_none() {
                return Err(de::Error::custom("number exceeds finite range"));
            }
            Ok(value)
        }
    }
}

struct ObjectVisitor {
    depth: usize,
}

impl<'de> Visitor<'de> for ObjectVisitor {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a JSON object with unique fields")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut access: M) -> Result<Value, M::Error> {
        let mut fields = Map::new();
        while let Some((key, raw)) = access.next_entry::<String, &RawValue>()? {
            let value = parse_value(raw, self.depth + 1).map_err(de::Error::custom)?;
            if fields.insert(key, value).is_some() {
                return Err(de::Error::custom("duplicate object field"));
            }
        }
        Ok(Value::Object(fields))
    }
}
