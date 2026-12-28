//! Signed URLs and forms, for a mock of the server that hands them out.
//! `presign()` of the `ferrimock` package is the way in.

use napi::bindgen_prelude::*;
use napi_derive::napi;

use ferrimock::storage::sign;

fn failure(e: impl std::fmt::Display) -> Error {
    Error::from_reason(e.to_string())
}

#[napi]
pub fn presign(url: String, options: serde_json::Value) -> Result<String> {
    let wanted = ferrimock::config::from_code(options, &[]).map_err(failure)?;
    sign::presign(&url, &wanted).map_err(failure)
}

#[napi(ts_return_type = "{ url: string; fields: Record<string, string> }")]
pub fn presign_form(url: String, options: serde_json::Value) -> Result<serde_json::Value> {
    let wanted = ferrimock::config::from_code(options, &[]).map_err(failure)?;
    sign::presign_form(&url, &wanted).map_err(failure)
}
