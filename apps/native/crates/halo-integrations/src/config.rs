use std::collections::HashSet;
use std::fmt;
use std::path::Path;

use serde::de::{self, MapAccess, Visitor};
use serde_json::{Map, Value, json, value::RawValue};

use crate::files::Snapshot;
use crate::{Error, HookPaths};

const AGY: &[&str] = &["PreToolUse", "PostToolUse", "PreInvocation", "Stop"];
const AGY_ALIASES: &[&str] = &["preToolUse", "postToolUse", "preInvocation", "stop"];
const CURSOR: &[&str] = &[
    "sessionStart",
    "sessionEnd",
    "beforeSubmitPrompt",
    "preToolUse",
    "postToolUse",
    "postToolUseFailure",
    "stop",
    "afterAgentResponse",
];
const CODEX: &[&str] = &[
    "SessionStart",
    "SessionEnd",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "Stop",
    "Interrupt",
    "PreCompact",
    "PostCompact",
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Provider {
    Antigravity,
    Cursor,
    Codex,
}

impl Provider {
    fn name(self) -> &'static str {
        match self {
            Self::Antigravity => "agy",
            Self::Cursor => "cursor",
            Self::Codex => "codex",
        }
    }

    fn events(self) -> &'static [&'static str] {
        match self {
            Self::Antigravity => AGY,
            Self::Cursor => CURSOR,
            Self::Codex => CODEX,
        }
    }

    fn entry(self, event: &str, bridge: &Path) -> Value {
        let bridge = bridge.to_str().expect("validated integration path");
        let quoted = format!("'{}'", bridge.replace('\'', "'\\''"));
        let command = format!("{quoted} hook {} --event {event}", self.name());
        match self {
            Self::Antigravity if matches!(event, "PreToolUse" | "PostToolUse") => json!({
                "matcher": ".*",
                "hooks": [{ "type": "command", "command": command }]
            }),
            Self::Antigravity => json!({ "type": "command", "command": command }),
            Self::Cursor => json!({ "command": command }),
            Self::Codex => json!({
                "hooks": [{ "type": "command", "command": command, "timeout": 1 }]
            }),
        }
    }
}

pub(crate) struct Plan {
    pub(crate) content: Option<Vec<u8>>,
    pub(crate) legacy_complete: bool,
    pub(crate) native: bool,
}

pub(crate) fn prepare(
    provider: Provider,
    paths: &HookPaths,
    snapshot: Option<&Snapshot>,
) -> Result<Plan, Error> {
    let previous = match snapshot {
        Some(snapshot) => {
            let raw: &RawValue = serde_json::from_slice(&snapshot.bytes)
                .map_err(|error| Error::invalid(&paths.config, &error.to_string()))?;
            unique_keys(raw, 0)
                .map_err(|error| Error::invalid(&paths.config, &error.to_string()))?;
            serde_json::from_str(raw.get())
                .map_err(|error| Error::invalid(&paths.config, &error.to_string()))?
        }
        None if provider == Provider::Cursor => json!({ "version": 1, "hooks": {} }),
        None => json!({}),
    };
    let mut config = previous.clone();
    let root = object(&mut config, &paths.config, "hook config must be an object")?;
    let mut owned = Ownership {
        provider,
        paths,
        legacy_count: 0,
        legacy_coverage: HashSet::new(),
        native: false,
    };
    let hooks = if provider == Provider::Antigravity {
        // Also handle the flat registrations used by the repository's AGY
        // adapter template, and registrations inside existing named groups.
        strip_agy(root, &mut owned, true)?;
        for (name, value) in root.iter_mut() {
            if name != "agent-halo"
                && let Some(group) = value.as_object_mut()
            {
                strip_agy(group, &mut owned, false)?;
            }
        }
        let namespace = root.entry("agent-halo").or_insert_with(|| json!({}));
        let hooks = object(
            namespace,
            &paths.config,
            "AGY agent-halo group must be an object",
        )?;
        strip_agy(hooks, &mut owned, true)?;
        hooks
    } else {
        let hooks = root.entry("hooks").or_insert_with(|| json!({}));
        object(hooks, &paths.config, "hooks must be an object")?
    };

    for event in provider.events() {
        let list = hooks.entry(*event).or_insert_with(|| json!([]));
        let entries = array(list, &paths.config, event)?;
        if provider != Provider::Antigravity {
            strip_entries(entries, &mut owned, event)?;
        }
        entries.push(provider.entry(event, &paths.bridge));
    }

    let content = (config != previous)
        .then(|| serde_json::to_vec_pretty(&config))
        .transpose()
        .map_err(|error| Error::invalid(&paths.config, &error.to_string()))?;
    Ok(Plan {
        content,
        legacy_complete: owned.legacy_count == provider.events().len()
            && owned.legacy_count == owned.legacy_coverage.len(),
        native: owned.native,
    })
}

fn object<'a>(
    value: &'a mut Value,
    path: &Path,
    message: &str,
) -> Result<&'a mut Map<String, Value>, Error> {
    value
        .as_object_mut()
        .ok_or_else(|| Error::invalid(path, message))
}

fn array<'a>(value: &'a mut Value, path: &Path, event: &str) -> Result<&'a mut Vec<Value>, Error> {
    value
        .as_array_mut()
        .ok_or_else(|| Error::invalid(path, &format!("{event} hooks must be an array")))
}

fn strip_agy(
    hooks: &mut Map<String, Value>,
    owned: &mut Ownership<'_>,
    strict: bool,
) -> Result<(), Error> {
    for event in AGY.iter().chain(AGY_ALIASES) {
        if let Some(list) = hooks.get_mut(*event) {
            if !strict && !list.is_array() {
                continue;
            }
            let entries = array(list, &owned.paths.config, event)?;
            strip_entries(entries, owned, event)?;
        }
    }
    Ok(())
}

fn strip_entries(
    entries: &mut Vec<Value>,
    owned: &mut Ownership<'_>,
    event: &'static str,
) -> Result<(), Error> {
    let path = &owned.paths.config;
    for entry in entries.iter() {
        if !entry.is_object() {
            return Err(Error::invalid(
                path,
                &format!("{event} contains a non-object hook"),
            ));
        }
        if owned.provider != Provider::Cursor
            && let Some(handlers) = entry.get("hooks")
            && !handlers
                .as_array()
                .is_some_and(|handlers| handlers.iter().all(Value::is_object))
        {
            return Err(Error::invalid(
                path,
                &format!("{event} contains an invalid hook group"),
            ));
        }
    }

    entries.retain_mut(|entry| {
        let registration = entry
            .get("matcher")
            .is_none_or(|matcher| matcher == ".*")
            .then_some(event);
        let direct = owned.provider != Provider::Codex && owned.matches(entry, registration);
        if owned.provider == Provider::Cursor {
            return !direct;
        }
        let Some(handlers) = entry.get_mut("hooks").and_then(Value::as_array_mut) else {
            return !direct;
        };
        let count = handlers.len();
        handlers.retain(|handler| !owned.matches(handler, registration));
        let keep_handlers = !handlers.is_empty() || (count == handlers.len() && !direct);
        let fields = entry.as_object_mut().unwrap();
        if direct {
            fields.shift_remove("command");
            fields.shift_remove("type");
        }
        keep_handlers
            || fields
                .keys()
                .any(|key| !matches!(key.as_str(), "hooks" | "matcher"))
    });
    Ok(())
}

struct Ownership<'a> {
    provider: Provider,
    paths: &'a HookPaths,
    legacy_count: usize,
    legacy_coverage: HashSet<&'static str>,
    native: bool,
}

impl Ownership<'_> {
    fn matches(&mut self, entry: &Value, registration: Option<&'static str>) -> bool {
        if self.provider != Provider::Cursor
            && entry
                .get("type")
                .is_some_and(|kind| kind.as_str() != Some("command"))
        {
            return false;
        }
        let Some(command) = entry.get("command").and_then(Value::as_str) else {
            return false;
        };
        let words = shell_words::split(command).unwrap_or_default();
        let args: Vec<_> = words.iter().map(String::as_str).collect();
        let event_supported = |event: &str| self.provider.events().contains(&event);
        if let [program, "hook", provider, "--event", event] = args.as_slice()
            && *provider == self.provider.name()
            && event_supported(event)
            && (Path::new(program) == self.paths.bridge
                || Path::new(program)
                    .file_name()
                    .is_some_and(|name| name == "halo-bridge"))
        {
            self.native = true;
            return true;
        }
        let legacy_name = format!("agent-halo-{}-hook.mjs", self.provider.name());
        if let [node, script, "--event", event] = args.as_slice()
            && Path::new(node)
                .file_name()
                .is_some_and(|name| name == "node")
            && event_supported(event)
            && (Path::new(script) == self.paths.legacy_script
                || Path::new(script)
                    .file_name()
                    .is_some_and(|name| name == legacy_name.as_str()))
        {
            self.legacy_count += 1;
            if *node == "node"
                && Path::new(script) == self.paths.legacy_script
                && let Some(registration) = registration
            {
                let canonical = if self.provider == Provider::Antigravity {
                    AGY_ALIASES
                        .iter()
                        .position(|alias| *alias == registration)
                        .map_or(registration, |index| AGY[index])
                } else {
                    registration
                };
                if canonical == *event {
                    self.legacy_coverage.insert(canonical);
                }
            }
            return true;
        }
        // The old AGY installer did not quote paths containing spaces.
        if self.provider == Provider::Antigravity
            && self.provider.events().iter().any(|event| {
                command
                    == format!(
                        "node {} --event {event}",
                        self.paths.legacy_script.display()
                    )
            })
        {
            self.legacy_count += 1;
            return true;
        }
        false
    }
}

// serde_json's Value uses last-wins semantics for duplicate keys. An explicit
// install must reject those inputs before a rewrite discards their contents.
fn unique_keys(raw: &RawValue, depth: usize) -> Result<(), serde_json::Error> {
    if depth >= 128 {
        return Err(de::Error::custom("hook JSON is nested too deeply"));
    }
    match raw.get().as_bytes().first() {
        Some(b'{') => {
            struct ObjectVisitor(usize);
            impl<'de> Visitor<'de> for ObjectVisitor {
                type Value = ();

                fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                    out.write_str("an object with unique keys")
                }

                fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
                    let mut seen = HashSet::new();
                    while let Some((key, value)) = map.next_entry::<String, &RawValue>()? {
                        if !seen.insert(key) {
                            return Err(de::Error::custom("duplicate key in hook JSON"));
                        }
                        unique_keys(value, self.0 + 1).map_err(de::Error::custom)?;
                    }
                    Ok(())
                }
            }
            serde::de::Deserializer::deserialize_map(
                &mut serde_json::Deserializer::from_str(raw.get()),
                ObjectVisitor(depth),
            )
        }
        Some(b'[') => {
            for value in serde_json::from_str::<Vec<&RawValue>>(raw.get())? {
                unique_keys(value, depth + 1)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}
