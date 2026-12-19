//! Exercises overview publication hygiene without publication effects.
#![no_main]

use std::path::Path;

use libfuzzer_sys::fuzz_target;
use ss_ai_review::overview_text_is_publishable;

fuzz_target!(|data: &[u8]| {
    let output = Path::new("/__overview_fuzz_output__");
    let skill = Path::new("/__overview_fuzz_skill__");
    let validate = |text: &str| overview_text_is_publishable(text, output, skill);

    assert!(validate("# Free-form overview\n\nSubstantive analysis."));
    assert!(!validate("/__overview_fuzz_output__/report.md"));
    assert!(!validate("/__overview_fuzz_skill__/recipe.md"));
    assert!(!validate("Unresolved {{PLACEHOLDER}}"));

    // The lossy conversion supplies arbitrary Unicode text to the publication
    // hygiene gate without asserting a structural heading contract.
    let bytes = data.get(..data.len().min(1024)).unwrap();
    let arbitrary = String::from_utf8_lossy(bytes);
    _ = validate(&arbitrary);
});
