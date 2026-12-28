use std::path::PathBuf;

use ferrimock::services::learn::{LearnRequest, learn_from};
use ferrimock::spec::learn::Language;
use napi::bindgen_prelude::*;
use napi_derive::napi;

#[napi(object, namespace = "services")]
pub struct JsLearnInput {
    /// Sessions and HAR files, or directories with them.
    pub recordings: Vec<String>,
    /// Directory for the files. Left out, none are written.
    pub output: Option<String>,
    /// Name of the files, instead of one made from the host.
    pub name: Option<String>,
    /// Learn the traffic to these hosts and their subdomains only.
    pub domains: Option<Vec<String>>,
    /// `ts` for `records.ts` and `handlers.ts`, or `yaml` for a mock file.
    #[napi(js_name = "as", ts_type = "'ts' | 'yaml'")]
    pub written_as: Option<String>,
    /// Write over what somebody changed.
    pub force: Option<bool>,
}

#[napi(object, namespace = "services")]
pub struct JsLearnedFile {
    pub name: String,
    pub content: Buffer,
}

#[napi(object, namespace = "services")]
pub struct JsLearnResult {
    pub report: serde_json::Value,
    pub files: Vec<JsLearnedFile>,
    /// Where the files are, when they were written.
    pub written: Vec<String>,
    /// Places where somebody has changed what was learned otherwise now.
    pub kept: serde_json::Value,
}

/// Learn an API from recordings of its traffic.
#[napi(namespace = "services")]
pub async fn learn(input: JsLearnInput) -> Result<JsLearnResult> {
    let request = LearnRequest {
        recordings: input.recordings.into_iter().map(PathBuf::from).collect(),
        output: input.output.map(PathBuf::from),
        name: input.name,
        domains: input.domains.unwrap_or_default(),
        language: match input.written_as.as_deref() {
            None | Some("ts") => Language::TypeScript,
            Some("yaml") => Language::Yaml,
            Some(other) => {
                return Err(Error::from_reason(format!(
                    "`as` is `ts` or `yaml`, and not `{other}`"
                )));
            }
        },
        force: input.force.unwrap_or(false),
    };
    let learned = Box::pin(learn_from(&request))
        .await
        .map_err(|e| Error::from_reason(e.to_string()))?;
    Ok(JsLearnResult {
        report: serde_json::to_value(&learned.report)
            .map_err(|e| Error::from_reason(e.to_string()))?,
        kept: serde_json::to_value(&learned.kept).map_err(|e| Error::from_reason(e.to_string()))?,
        files: learned
            .files
            .into_iter()
            .map(|file| JsLearnedFile {
                name: file.name,
                content: file.content.into(),
            })
            .collect(),
        written: learned
            .written
            .iter()
            .map(|path| path.display().to_string())
            .collect(),
    })
}
