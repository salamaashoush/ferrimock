//! MSW's `isCommonAssetRequest(request)`.

// A function of a script's takes its arguments by value.
#![allow(clippy::needless_pass_by_value)]

use ferrijs::js::{Ctx, Func, Object};

use crate::types::is_common_asset_url;

fn is_common_asset_request(request: Object<'_>) -> ferrijs::js::Result<bool> {
    Ok(is_common_asset_url(&request.get::<_, String>("url")?))
}

pub fn install(ctx: &Ctx<'_>) -> ferrijs::js::Result<()> {
    ctx.globals()
        .set("isCommonAssetRequest", Func::from(is_common_asset_request))
}
