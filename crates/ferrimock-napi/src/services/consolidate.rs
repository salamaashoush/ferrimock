use ferrimock::services::consolidate::{
    ConsolidateRequest, DeclarativeProfile, consolidate_with_request,
};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::path::PathBuf;

#[napi(object, namespace = "services")]
pub struct JsConsolidateInput {
    pub input: String,
    pub format: Option<String>,
    pub min_pattern: Option<u32>,
    pub enable_templates: Option<bool>,
    /// Generalize lone recordings instead of reproducing them verbatim.
    pub generalize: Option<bool>,
    /// Inline declarative consolidation profile: JSON string, YAML string, or plain object.
    pub profile: Option<serde_json::Value>,
    /// Explicit JSON/YAML string for a declarative consolidation profile (alias for `profile`).
    pub profile_json: Option<String>,
    /// Path to a JSON or YAML declarative consolidation profile file.
    pub profile_path: Option<String>,
}

#[napi(object, namespace = "services")]
pub struct JsConsolidateResult {
    pub content: String,
    pub mocks_before: u32,
    pub mocks_after: u32,
    pub input_size: f64,
    pub output_size: f64,
}

fn parse_inline_profile(
    profile: Option<serde_json::Value>,
    profile_json: Option<String>,
) -> Result<Option<DeclarativeProfile>> {
    if let Some(val) = profile
        && !val.is_null()
    {
        let parsed = match val {
            serde_json::Value::String(s) => DeclarativeProfile::from_str_auto(&s)
                .map_err(|e| Error::from_reason(e.to_string()))?,
            other => {
                let p: DeclarativeProfile = serde_json::from_value(other).map_err(|e| {
                    Error::from_reason(format!("Invalid consolidation profile: {e}"))
                })?;
                p.validate()
                    .map_err(|e| Error::from_reason(e.to_string()))?;
                p
            }
        };
        return Ok(Some(parsed));
    }

    if let Some(raw) = profile_json {
        let parsed = DeclarativeProfile::from_str_auto(&raw)
            .map_err(|e| Error::from_reason(e.to_string()))?;
        return Ok(Some(parsed));
    }

    Ok(None)
}

#[napi(namespace = "services")]
pub async fn consolidate(input: JsConsolidateInput) -> Result<JsConsolidateResult> {
    let profile = parse_inline_profile(input.profile, input.profile_json)?;
    let profile_path = input.profile_path.map(PathBuf::from);

    let result = consolidate_with_request(ConsolidateRequest {
        input: input.input,
        format: input.format.unwrap_or_else(|| "json".into()),
        min_pattern: input.min_pattern.unwrap_or(3) as usize,
        enable_templates: input.enable_templates.unwrap_or(true),
        generalize: input.generalize.unwrap_or(false),
        profile,
        profile_path,
    })
    .await
    .map_err(|e| Error::from_reason(e.to_string()))?;

    Ok(JsConsolidateResult {
        content: result.content,
        mocks_before: result.mocks_before as u32,
        mocks_after: result.mocks_after as u32,
        input_size: result.input_size as f64,
        output_size: result.output_size as f64,
    })
}
