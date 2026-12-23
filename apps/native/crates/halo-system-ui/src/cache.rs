use halo_system::usage::{
    UsageBarChartPoint, UsageMetricLine, UsageProgressFormat, UsageProvider, UsageSnapshot,
};
use serde::{Deserialize, Deserializer, de::Error as _};
use serde_json::value::RawValue;

use crate::model::usage_diagnostic;

const MAX_ENTRY_BYTES: usize = 1024 * 1024;

/// Encode a successful snapshot for private host-managed storage.
pub fn encode_usage_cache(snapshot: &UsageSnapshot) -> Result<String, String> {
    if usage_diagnostic(snapshot).is_some() || snapshot.fetched_at.trim().is_empty() {
        return Err("Usage cache requires a dated, successful snapshot".into());
    }
    let json = serde_json::to_string(snapshot).map_err(|error| error.to_string())?;
    // Validate the same supported wire shape, including finite number fields.
    decode_usage_cache(&json)?;
    Ok(json)
}

pub(crate) fn decode_usage_cache(json: &str) -> Result<UsageSnapshot, String> {
    if json.len() > MAX_ENTRY_BYTES {
        return Err("Usage cache entry exceeds 1 MiB".into());
    }
    let cached: CachedSnapshot<'_> = decode_json(json)?;
    let snapshot = UsageSnapshot {
        provider_id: cached.provider_id,
        display_name: cached.display_name,
        plan: cached.plan,
        lines: cached
            .lines
            .into_iter()
            .map(decode_metric)
            .collect::<Result<_, _>>()?,
        fetched_at: cached.fetched_at,
    };
    if snapshot.fetched_at.trim().is_empty() || usage_diagnostic(&snapshot).is_some() {
        return Err("Usage cache requires a dated, successful snapshot".into());
    }
    Ok(snapshot)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CachedSnapshot<'a> {
    provider_id: UsageProvider,
    display_name: String,
    plan: Option<String>,
    #[serde(borrow)]
    lines: Vec<&'a RawValue>,
    fetched_at: String,
}

#[derive(Deserialize)]
struct CachedMetricTag {
    #[serde(rename = "type")]
    kind: CachedMetricKind,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum CachedMetricKind {
    Progress,
    Text,
    BarChart,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CachedProgress {
    label: String,
    #[serde(deserialize_with = "decode_finite_number")]
    used: f64,
    #[serde(deserialize_with = "decode_finite_number")]
    limit: f64,
    format: CachedProgressFormat,
    resets_at: Option<String>,
    period_duration_ms: Option<u64>,
}

#[derive(Deserialize)]
struct CachedText {
    label: String,
    value: String,
}

#[derive(Deserialize)]
struct CachedChart {
    label: String,
    points: Vec<CachedPoint>,
    note: Option<String>,
    color: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum CachedProgressFormat {
    Percent,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CachedPoint {
    label: String,
    #[serde(deserialize_with = "decode_finite_number")]
    value: f64,
    value_label: String,
}

fn decode_json<'a, T: Deserialize<'a>>(json: &'a str) -> Result<T, String> {
    serde_json::from_str(json).map_err(|error| error.to_string())
}

fn decode_metric(raw: &RawValue) -> Result<UsageMetricLine, String> {
    // Read the discriminator first. Each metric's fields decode directly from
    // JSON so serde's tagged-enum buffer cannot turn decimal tokens into maps.
    let json = raw.get();
    let CachedMetricTag { kind } = decode_json(json)?;
    Ok(match kind {
        CachedMetricKind::Progress => {
            let CachedProgress {
                label,
                used,
                limit,
                format: CachedProgressFormat::Percent,
                resets_at,
                period_duration_ms,
            } = decode_json(json)?;
            UsageMetricLine::Progress {
                label,
                used,
                limit,
                format: UsageProgressFormat::Percent,
                resets_at,
                period_duration_ms,
            }
        }
        CachedMetricKind::Text => {
            let CachedText { label, value } = decode_json(json)?;
            UsageMetricLine::Text { label, value }
        }
        CachedMetricKind::BarChart => {
            let CachedChart {
                label,
                note,
                color,
                points,
            } = decode_json(json)?;
            UsageMetricLine::BarChart {
                label,
                note,
                color,
                points: points
                    .into_iter()
                    .map(|point| UsageBarChartPoint {
                        label: point.label,
                        value: point.value,
                        value_label: point.value_label,
                    })
                    .collect(),
            }
        }
    })
}

fn decode_finite_number<'de, D: Deserializer<'de>>(decoder: D) -> Result<f64, D::Error> {
    // A raw JSON token preserves its decimal representation in both host modes.
    let raw = <&RawValue>::deserialize(decoder)?;
    raw.get()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .ok_or_else(|| D::Error::custom("expected a finite JSON number"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wire(metric: &str) -> String {
        format!(
            r#"{{"providerId":"cursor","displayName":"Cursor","fetchedAt":"2026-12-23T05:30:00Z","lines":[{metric}]}}"#
        )
    }

    #[test]
    fn cache_round_trips_fractional_progress_and_chart_metrics() {
        let snapshot = UsageSnapshot {
            provider_id: UsageProvider::Cursor,
            display_name: "Cursor".into(),
            fetched_at: "2026-12-23T05:30:00Z".into(),
            plan: None,
            lines: vec![
                UsageMetricLine::Progress {
                    label: "Current period".into(),
                    used: 0.10000000000000003,
                    limit: 100.125,
                    format: UsageProgressFormat::Percent,
                    resets_at: None,
                    period_duration_ms: Some(900_719_925_474_099_993),
                },
                UsageMetricLine::BarChart {
                    label: "Activity".into(),
                    points: vec![UsageBarChartPoint {
                        label: "Day".into(),
                        value: 1.2345678901234567,
                        value_label: "1.23".into(),
                    }],
                    note: None,
                    color: None,
                },
            ],
        };
        let json = encode_usage_cache(&snapshot).expect("finite typed metrics must encode");
        let decoded = decode_usage_cache(&json).expect("encoded snapshot must decode");
        assert_eq!(
            serde_json::to_string(&snapshot).unwrap(),
            serde_json::to_string(&decoded).unwrap()
        );
    }

    #[test]
    fn cache_rejects_missing_invalid_and_duplicate_numeric_fields() {
        for value in [
            r#""1.5""#,
            r#"{"$serde_json::private::Number":"1.5"}"#,
            "null",
            "true",
            "1e500",
        ] {
            let line = format!(
                r#"{{"type":"progress","label":"Quota","used":{value},"limit":100,"format":{{"kind":"percent"}}}}"#
            );
            assert!(
                decode_usage_cache(&wire(&line)).is_err(),
                "accepted {value}"
            );
        }
        for line in [
            r#"{"type":"progress","label":"Quota","limit":100,"format":{"kind":"percent"}}"#,
            r#"{"type":"progress","label":"Quota","used":1,"used":2,"limit":100,"format":{"kind":"percent"}}"#,
            r#"{"type":"barChart","label":"Quota","points":[{"label":"Day","value":"71.25","valueLabel":"x"}]}"#,
            r#"{"type":"text","type":"barChart","label":"Quota","value":"x"}"#,
        ] {
            assert!(decode_usage_cache(&wire(line)).is_err(), "accepted {line}");
        }
    }
}
