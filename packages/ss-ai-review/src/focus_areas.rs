//! Prepares and verifies the user-scoped focus-area queue for one assessment.

use std::fs;
use std::path::Path;

use ohno::AppError;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ss_ai_assessment::{FocusAreaBinding, FocusAreaRef, Inventory};
use ss_ai_review_workflow::focus_area_consumer::{
    VerifiedUserFocusAreas, focus_area_applies_to_paths, load_verified_user_focus_areas,
};

use crate::Clock;
use crate::error::fail;

/// Binds only verified focus areas applicable to either side of each changed path.
pub(crate) fn verify(
    focus_session: &Path,
    clock: &dyn Clock,
) -> Result<VerifiedUserFocusAreas, AppError> {
    load_verified_user_focus_areas(focus_session, clock)
}

/// Filters a verified preparation against the captured comparison's exact paths.
pub(crate) fn prepare_binding(
    verified: &VerifiedUserFocusAreas,
    inventory: &Inventory,
) -> Result<FocusAreaBinding, AppError> {
    let changed_paths = inventory
        .changes
        .iter()
        .flat_map(|change| {
            change
                .old
                .iter()
                .chain(change.new.iter())
                .map(|side| side.path.as_str())
        })
        .collect::<Vec<_>>();
    let mut focus_areas = Vec::new();
    let mut excluded_focus_area_ids = Vec::new();
    for focus_area in &verified.focus_areas {
        if focus_area_applies_to_paths(Some(&focus_area.applicability_map), &changed_paths)? {
            focus_areas.push(FocusAreaRef {
                focus_area_id: focus_area.id.clone(),
                title: focus_area.title.clone(),
                file_path: focus_area
                    .file_path
                    .to_str()
                    .ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Focus-area path is not valid UTF-8",
                        )
                    })?
                    .to_owned(),
                file_sha256: focus_area.file_sha256.clone(),
            });
        } else {
            excluded_focus_area_ids.push(focus_area.id.clone());
        }
    }
    focus_areas.sort_by(|left, right| left.focus_area_id.cmp(&right.focus_area_id));
    excluded_focus_area_ids.sort();
    Ok(FocusAreaBinding {
        source_digest: verified.source_digest.clone(),
        focus_areas,
        excluded_focus_area_ids,
    })
}

/// Confirms an existing assessment remains bound to the requested verified set.
pub(crate) fn binding_matches(
    existing: &FocusAreaBinding,
    verified: &VerifiedUserFocusAreas,
    inventory: &Inventory,
) -> Result<bool, AppError> {
    let regenerated = prepare_binding(verified, inventory)?;
    if existing.source_digest != regenerated.source_digest {
        return Ok(false);
    }
    let identity = |binding: &FocusAreaBinding| {
        let mut files = binding
            .focus_areas
            .iter()
            .map(|focus_area| {
                let file_name = Path::new(&focus_area.file_path)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default()
                    .to_owned();
                (file_name, focus_area.file_sha256.clone())
            })
            .collect::<Vec<_>>();
        files.sort();
        files
    };
    Ok(identity(existing) == identity(&regenerated))
}

/// Verifies a live complete focus-area file and returns one bounded UTF-8 page.
pub(crate) fn read_focus_area(
    focus_area: &FocusAreaRef,
    offset: usize,
    limit: usize,
) -> Result<Value, AppError> {
    if limit == 0 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Focus-area read limit must be non-zero",
        ));
    }
    let bytes = fs::read(&focus_area.file_path)?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
    if digest != focus_area.file_sha256 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Focus-area file changed after assessment preparation",
        ));
    }
    focus_area_page(focus_area, std::str::from_utf8(&bytes)?, offset, limit)
}

/// Bounds one focus-area page by characters and its serialized response size.
fn focus_area_page(
    focus_area: &FocusAreaRef,
    document: &str,
    offset: usize,
    limit: usize,
) -> Result<Value, AppError> {
    // Match the evidence reader's tool-response transport ceiling.
    const RESPONSE_BYTES: usize = 16_384;

    let total_characters = document.chars().count();
    if offset > total_characters {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Focus-area read offset exceeds file length",
        ));
    }
    let remaining: String = document.chars().skip(offset).take(limit).collect();
    let mut take_characters = remaining.chars().count();
    loop {
        let text: String = remaining.chars().take(take_characters).collect();
        let next_offset = offset.saturating_add(take_characters);
        let complete = next_offset >= total_characters;
        let payload = json!({
            "focusAreaId": focus_area.focus_area_id,
            "fileSha256": focus_area.file_sha256,
            "offset": offset,
            "nextOffset": if complete { None } else { Some(next_offset) },
            "totalCharacters": total_characters,
            "complete": complete,
            "text": text
        });
        // The CLI appends one newline after every JSON response.
        if serde_json::to_vec(&payload)?.len().saturating_add(1) <= RESPONSE_BYTES {
            return Ok(payload);
        }
        if take_characters <= 1 {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Focus-area page exceeds the response limit",
            ));
        }
        take_characters /= 2;
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "The tests assert exact fields in JSON objects they construct"
    )]

    use super::*;
    use std::path::PathBuf;

    use ss_ai_assessment::{Change, Content, Side};
    use ss_ai_review_workflow::focus_area_consumer::PreparedFocusArea;

    fn focus_area() -> FocusAreaRef {
        FocusAreaRef {
            focus_area_id: "rules".to_owned(),
            title: "Rules".to_owned(),
            file_path: "focus-rules.md".to_owned(),
            file_sha256: "digest".to_owned(),
        }
    }

    #[test]
    fn focus_area_pages_advance_for_multibyte_characters_at_limit_one() {
        let focus_area = focus_area();
        let first = focus_area_page(&focus_area, "é終", 0, 1).unwrap();
        assert_eq!(first["text"], "é");
        assert_eq!(first["nextOffset"], 1);
        assert_eq!(first["totalCharacters"], 2);
        assert_eq!(first["complete"], false);

        let second = focus_area_page(&focus_area, "é終", 1, 1).unwrap();
        assert_eq!(second["text"], "終");
        assert_eq!(second["nextOffset"], Value::Null);
        assert_eq!(second["complete"], true);
    }

    #[test]
    fn focus_area_pages_bound_escaped_json_responses() {
        let focus_area = focus_area();
        let document = "\"\\".repeat(20_000);
        let page = focus_area_page(&focus_area, &document, 0, document.chars().count()).unwrap();
        assert!(serde_json::to_vec(&page).unwrap().len().saturating_add(1) <= 16_384);
        assert_eq!(page["offset"], 0);
        assert_eq!(
            page["nextOffset"],
            page["text"].as_str().unwrap().chars().count()
        );
        assert_eq!(page["complete"], false);
    }

    #[test]
    fn repeated_prepare_recomputes_changed_applicability() {
        let inventory = Inventory {
            old_commit: "a".repeat(40),
            new_commit: "b".repeat(40),
            old_tree: "c".repeat(40),
            new_tree: "d".repeat(40),
            target_projection: None,
            changes: vec![Change {
                id: "change".to_owned(),
                kind: "M".to_owned(),
                old: Some(Side {
                    path: "docs/guide.md".to_owned(),
                    object: "a".repeat(40),
                    mode: "100644".to_owned(),
                    content: Content::Text {
                        text: "old".to_owned(),
                    },
                }),
                new: None,
            }],
            complete: true,
        };
        let applicability = |base: &str| {
            json!({
                "schemaVersion": 2,
                "categories": [{"id": "guidance", "title": "Guidance"}],
                "chapters": [{
                    "id": "rule",
                    "categoryId": "guidance",
                    "content": {
                        "root": "instruction-set-raw",
                        "path": "rules.md",
                        "startLine": 1,
                        "endLine": 1
                    },
                    "sources": [{
                        "root": "instruction-set-source",
                        "path": "rules.md",
                        "startLine": 1,
                        "endLine": 1
                    }],
                    "applicability": [{
                        "effectiveScope": "Selected files",
                        "necessaryPathScope": {"base": base, "include": ["**"]},
                        "pathScope": {"base": base, "include": ["**"]},
                        "declarations": [{
                            "root": "instruction-set-source",
                            "path": "rules.md",
                            "startLine": 1,
                            "endLine": 1
                        }],
                        "origins": [],
                        "uncertainties": []
                    }]
                }]
            })
        };
        let original = VerifiedUserFocusAreas {
            source_digest: "source".to_owned(),
            focus_areas: vec![PreparedFocusArea {
                id: "guidance".to_owned(),
                title: "Guidance".to_owned(),
                file_path: PathBuf::from("focus-guidance.md"),
                file_sha256: "unchanged-digest".to_owned(),
                applicability_map: applicability("src"),
            }],
        };
        let existing = prepare_binding(&original, &inventory).unwrap();
        assert!(existing.focus_areas.is_empty());

        let regenerated = VerifiedUserFocusAreas {
            source_digest: original.source_digest,
            focus_areas: vec![PreparedFocusArea {
                id: "guidance".to_owned(),
                title: "Guidance".to_owned(),
                file_path: PathBuf::from("focus-guidance.md"),
                file_sha256: "unchanged-digest".to_owned(),
                applicability_map: applicability("docs"),
            }],
        };
        assert!(!binding_matches(&existing, &regenerated, &inventory).unwrap());
    }

    #[test]
    fn repeated_prepare_matches_republished_files_by_logical_identity() {
        let inventory = Inventory {
            old_commit: "a".repeat(40),
            new_commit: "b".repeat(40),
            old_tree: "c".repeat(40),
            new_tree: "d".repeat(40),
            target_projection: None,
            changes: Vec::new(),
            complete: true,
        };
        let verified = VerifiedUserFocusAreas {
            source_digest: "source".to_owned(),
            focus_areas: vec![PreparedFocusArea {
                id: "guidance".to_owned(),
                title: "Guidance".to_owned(),
                file_path: PathBuf::from("fa/p-11111111/focus-areas/focus-guidance.md"),
                file_sha256: "digest".to_owned(),
                applicability_map: json!({
                    "schemaVersion": 2,
                    "categories": [{"id": "guidance", "title": "Guidance"}],
                    "chapters": [{
                        "id": "rule",
                        "categoryId": "guidance",
                        "content": {
                            "root": "instruction-set-raw",
                            "path": "rules.md",
                            "startLine": 1,
                            "endLine": 1
                        },
                        "sources": [{
                            "root": "instruction-set-source",
                            "path": "rules.md",
                            "startLine": 1,
                            "endLine": 1
                        }],
                        "applicability": [{
                            "effectiveScope": "All files",
                            "pathScope": null,
                            "declarations": [{
                                "root": "instruction-set-source",
                                "path": "rules.md",
                                "startLine": 1,
                                "endLine": 1
                            }],
                            "origins": [],
                            "uncertainties": []
                        }]
                    }]
                }),
            }],
        };
        let existing = prepare_binding(&verified, &inventory).unwrap();
        let mut republished = VerifiedUserFocusAreas {
            source_digest: "source".to_owned(),
            focus_areas: verified.focus_areas,
        };
        republished.focus_areas[0].file_path =
            PathBuf::from("fa/p-22222222/focus-areas/focus-guidance.md");
        assert!(binding_matches(&existing, &republished, &inventory).unwrap());
    }
}
