//! A HAR file, however broken, is loaded and checked without a panic.
#![no_main]

use ferrimock::engine::MockRegistry;
use ferrimock_verify::{CheckConfig, check_har_trace};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|text: &str| {
    if text.len() > 8192 {
        return;
    }
    let registry = MockRegistry::isolated();
    let report = check_har_trace(text, &registry, &[], &[], &CheckConfig::default());
    let _ = (report.render_text(), report.to_sarif_json());
    ferrimock_fuzz::run(async {
        let _ = registry.load_har_str(text, Default::default()).await;
    });
});
