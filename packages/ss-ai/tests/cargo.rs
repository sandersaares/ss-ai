//! Executable contract for local, provider-independent Cargo inventory.
#![allow(
    clippy::indexing_slicing,
    reason = "Test fixtures assert known JSON fields"
)]

use std::ffi::OsString;
use std::fs;
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::Value;
use ss_ai::Clock;
use tempfile::TempDir;

/// Gives virtual-workspace inventory tests a stable scan timestamp.
struct InventoryClock;

impl Clock for InventoryClock {
    fn now(&self) -> Timestamp {
        "2026-12-23T07:00:00Z".parse().expect("inventory timestamp")
    }

    fn wait(&self, _duration: Duration) -> Result<(), AppError> {
        Ok(())
    }
}

/// Runs the installed command with no usable provider executable.
fn inventory(root: &Path, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .current_dir(root)
        .env("PATH", root)
        .args(["cargo", "inventory"])
        .args(arguments)
        .output()
        .unwrap()
}

/// Creates a workspace whose manifest bytes can be checked after publication.
fn workspace() -> TempDir {
    let root = TempDir::new().unwrap();
    fs::write(
        root.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"member\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.path().join("member")).unwrap();
    fs::write(
        root.path().join("member/Cargo.toml"),
        "[package]\nname = \"member\"\nversion = \"0.1.0\"\n[dependencies]\nserde = \"1.0\"\n",
    )
    .unwrap();
    root
}

#[test]
fn executable_reports_the_repository_name() {
    let executable = env!("CARGO_BIN_EXE_ss-ai");
    let version = Command::new(executable).arg("--version").output().unwrap();
    assert!(version.status.success());
    assert!(
        String::from_utf8(version.stdout)
            .unwrap()
            .starts_with("ss-ai ")
    );

    let help = Command::new(executable).arg("--help").output().unwrap();
    assert!(help.status.success());
    let help = String::from_utf8(help.stdout).unwrap();
    assert!(help.contains("ss-ai cargo --help"));
    assert!(!help.contains("ss-ai git --help"));
}

#[test]
fn stdout_contains_inventory_without_provider_authentication() {
    let root = workspace();
    let output = inventory(root.path(), &[]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let record: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(record["schemaVersion"], 1);
    assert_eq!(record["memberManifests"].as_array().unwrap().len(), 1);
    assert_eq!(record["dependencies"].as_array().unwrap().len(), 1);
    assert!(record["scannedAt"].as_str().unwrap().ends_with('Z'));
}

/// Virtual-workspace inheritance is reported without rewriting any manifest.
#[test]
fn inventory_section_all_reports_virtual_workspace_inheritance_without_modifying_manifests() {
    let root = TempDir::new().unwrap();
    let workspace_manifest = b"[workspace]\nmembers = [\"alpha\", \"beta\"]\nresolver = \"3\"\n\n[workspace.dependencies]\nserde = { version = \"1\", default-features = false }\nbeta = { version = \"0.1.0\", path = \"beta\" }\n";
    let alpha_manifest = b"[package]\nname = \"alpha\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = { workspace = true }\n\n[dev-dependencies]\nbeta = { workspace = true }\n";
    let beta_manifest = b"[package]\nname = \"beta\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde.workspace = true\n";
    fs::write(root.path().join("Cargo.toml"), workspace_manifest).unwrap();
    for (member, manifest) in [
        ("alpha", alpha_manifest.as_slice()),
        ("beta", beta_manifest.as_slice()),
    ] {
        fs::create_dir_all(root.path().join(member)).unwrap();
        fs::write(root.path().join(member).join("Cargo.toml"), manifest).unwrap();
    }
    let inventory_path = root.path().join("inventory.json");
    ss_ai::run_cargo(
        [
            OsString::from("ss-ai"),
            OsString::from("inventory"),
            OsString::from("--workspace-manifest"),
            root.path().join("Cargo.toml").into_os_string(),
            OsString::from("--output-path"),
            inventory_path.as_os_str().to_owned(),
        ],
        &InventoryClock,
    )
    .expect("inventory virtual workspace");
    let query = ss_ai::run_cargo(
        [
            OsString::from("ss-ai"),
            OsString::from("query"),
            OsString::from("--inventory-path"),
            inventory_path.as_os_str().to_owned(),
            OsString::from("--section"),
            OsString::from("all"),
        ],
        &InventoryClock,
    )
    .expect("query every inventory section");
    let page: Value = serde_json::from_str(&query).unwrap();
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 7);
    assert_eq!(
        items
            .iter()
            .filter(|item| item["section"] == "crates")
            .count(),
        2
    );
    let workspace_dependencies = items
        .iter()
        .filter(|item| item["section"] == "workspace-deps")
        .collect::<Vec<_>>();
    assert_eq!(workspace_dependencies.len(), 2);
    assert!(workspace_dependencies.iter().any(|item| {
        item["name"] == "beta" && item["path"] == "beta" && item["sameWorkspace"] == true
    }));
    let inherited = items
        .iter()
        .filter(|item| item["section"] == "crate-deps" && item["workspace"] == true)
        .collect::<Vec<_>>();
    assert_eq!(inherited.len(), 3);
    assert!(
        inherited
            .iter()
            .any(|item| item["name"] == "beta" && item["dependencySection"] == "dev-dependencies")
    );
    assert!(
        inherited
            .iter()
            .all(|item| item["defaultFeatures"].is_null())
    );
    assert_eq!(
        fs::read(root.path().join("Cargo.toml")).unwrap(),
        workspace_manifest
    );
    assert_eq!(
        fs::read(root.path().join("alpha/Cargo.toml")).unwrap(),
        alpha_manifest
    );
    assert_eq!(
        fs::read(root.path().join("beta/Cargo.toml")).unwrap(),
        beta_manifest
    );
}

#[test]
fn query_does_not_create_a_missing_inventory_directory() {
    let root = TempDir::new().unwrap();
    let missing = root.path().join("mistyped-session");
    let inventory = missing.join("inventory.json");
    let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .current_dir(root.path())
        .env("PATH", root.path())
        .args(["cargo", "query", "--inventory-path"])
        .arg(&inventory)
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();

    assert!(!output.status.success());
    assert!(stderr.contains("invalidInput"));
    assert!(stderr.contains("typos"));
    assert!(!missing.exists());
}

#[test]
fn output_is_atomically_replaced_and_summary_is_bounded() {
    let root = workspace();
    let output = root.path().join("reports/inventory.json");
    let result = inventory(
        root.path(),
        &[
            "--workspace-manifest",
            "Cargo.toml",
            "--output-path",
            "reports/inventory.json",
        ],
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let summary: Value = serde_json::from_slice(&result.stdout).unwrap();
    let expected_output = fs::canonicalize(output.parent().unwrap())
        .unwrap()
        .join(output.file_name().unwrap());
    assert_eq!(summary["outputPath"], expected_output.to_str().unwrap());
    assert_eq!(summary["memberCount"], 1);
    assert_eq!(summary["dependencyCount"], 1);
    let original = fs::read(&output).unwrap();
    let second = inventory(root.path(), &["--output-path", "reports/inventory.json"]);
    assert!(second.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&original).unwrap()["schemaVersion"],
        1
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&output).unwrap()).unwrap()["schemaVersion"],
        1
    );
    assert!(root.path().join("reports/inventory.json.lock").exists());
}

#[test]
fn manifests_and_hard_link_aliases_cannot_be_overwritten() {
    let root = workspace();
    let manifest = root.path().join("member/Cargo.toml");
    let original = fs::read(&manifest).unwrap();
    fs::hard_link(&manifest, root.path().join("alias")).unwrap();
    for path in ["member/Cargo.toml", "alias"] {
        let output = inventory(root.path(), &["--output-path", path]);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert_eq!(fs::read(&manifest).unwrap(), original);
    }
}

#[cfg(unix)]
#[test]
fn symlink_aliases_cannot_overwrite_manifests() {
    let root = workspace();
    symlink("Cargo.toml", root.path().join("alias")).unwrap();
    let original = fs::read(root.path().join("Cargo.toml")).unwrap();
    let output = inventory(root.path(), &["--output-path", "alias"]);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert_eq!(fs::read(root.path().join("Cargo.toml")).unwrap(), original);
}

#[cfg(unix)]
#[test]
fn manifest_alias_checks_preserve_literal_backslashes() {
    let root = TempDir::new().unwrap();
    fs::write(
        root.path().join("Cargo.toml"),
        "[workspace]\nmembers = ['member\\name']\n",
    )
    .unwrap();
    fs::create_dir_all(root.path().join("member\\name")).unwrap();
    let manifest = root.path().join("member\\name/Cargo.toml");
    let original = b"[package]\nname = 'member'\nversion = '0.1.0'\n";
    fs::write(&manifest, original).unwrap();
    let output = inventory(root.path(), &["--output-path", "member\\name/Cargo.toml"]);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert_eq!(fs::read(manifest).unwrap(), original);
}

#[cfg(unix)]
#[test]
fn non_utf8_output_path_fails_before_publication() {
    let root = workspace();
    let path = OsString::from_vec(b"invalid-\xff.json".to_vec());
    let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .current_dir(root.path())
        .args(["cargo", "inventory", "--output-path"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!root.path().join(path).exists());
}

#[test]
fn invalid_input_fails_without_success_json() {
    let root = workspace();
    let output = inventory(root.path(), &["--workspace-manifest", "missing.toml"]);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
}

/// Exercises Cargo query flags and the bounded file-delivery output contract.
#[test]
fn cargo_query_preserves_fields_and_spills_oversized_rows() {
    let root = TempDir::new().unwrap();
    fs::write(
        root.path().join("Cargo.toml"),
        concat!(
            "[package]\nname = \"service\"\nversion = \"0.1.0\"\n",
            "[workspace]\nmembers = [\"helper\"]\n",
            "[workspace.dependencies]\n",
            "explicit = { version = \"1.0.0\", default-features = false }\n",
            "unspecified = \"1.0.0\"\n",
            "[dependencies]\n",
            "helper = { path = \"helper\", version = \"0.1.0\" }\n",
            "[build-dependencies]\n",
            "build-helper = \"1.0.0\"\n",
            "helper = { path = \"helper\", version = \"0.1.0\" }\n",
            "[dev-dependencies]\n",
            "helper = { path = \"helper\", version = \"0.1.0\" }\n",
            "[target.'cfg(unix)'.build-dependencies]\n",
            "conditional-helper = \"1.0.0\"\n"
        ),
    )
    .unwrap();
    fs::create_dir_all(root.path().join("helper")).unwrap();
    fs::write(
        root.path().join("helper/Cargo.toml"),
        "[package]\nname = \"helper\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let inventory_path = root.path().join("inventory.json");
    let scanned = inventory(
        root.path(),
        &[
            "--workspace-manifest",
            "Cargo.toml",
            "--output-path",
            "inventory.json",
        ],
    );
    assert!(
        scanned.status.success(),
        "{}",
        String::from_utf8_lossy(&scanned.stderr)
    );
    let query = |section: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
            .current_dir(root.path())
            .env("PATH", root.path())
            .args(["cargo", "query", "--inventory-path"])
            .arg(&inventory_path)
            .args(["--section", section, "--offset", "0", "--limit", "100"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let workspace = query("workspace-deps");
    let workspace_items = workspace["items"].as_array().unwrap();
    let explicit = workspace_items
        .iter()
        .find(|item| item["name"] == "explicit")
        .unwrap();
    let unspecified = workspace_items
        .iter()
        .find(|item| item["name"] == "unspecified")
        .unwrap();
    assert_eq!(explicit["defaultFeatures"], false);
    assert_eq!(explicit["style"], "inline-table");
    assert_eq!(explicit["sameWorkspace"], false);
    assert!(unspecified["defaultFeatures"].is_null());

    let crates = query("crate-deps");
    let items = crates["items"].as_array().unwrap();
    assert_eq!(items.len(), 5);
    assert!(items.iter().any(|item| item["name"] == "build-helper"));
    assert!(
        items
            .iter()
            .any(|item| item["name"] == "conditional-helper")
    );
    let local: Vec<_> = items
        .iter()
        .filter(|item| item["name"] == "helper")
        .collect();
    assert_eq!(local.len(), 3);
    assert!(local.iter().all(|item| item["sameWorkspace"] == true));
    assert!(
        ["dependencies", "build-dependencies", "dev-dependencies"]
            .iter()
            .all(|section| {
                local
                    .iter()
                    .any(|item| item["dependencySection"] == *section)
            })
    );

    let large_feature = format!("feature-{}", "x".repeat(32_768));
    fs::write(
        root.path().join("Cargo.toml"),
        format!(
            "[package]\nname = \"large-row\"\nversion = \"0.1.0\"\n[dependencies]\nhuge = {{ version = \"1\", features = [\"{large_feature}\"] }}\n"
        ),
    )
    .unwrap();
    let large_inventory = inventory(
        root.path(),
        &[
            "--workspace-manifest",
            "Cargo.toml",
            "--output-path",
            "large-inventory.json",
        ],
    );
    assert!(large_inventory.status.success());
    let spilled = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .current_dir(root.path())
        .env("PATH", root.path())
        .args(["cargo", "query", "--inventory-path", "large-inventory.json"])
        .args(["--section", "crate-deps"])
        .output()
        .unwrap();
    assert!(
        spilled.status.success(),
        "{}",
        String::from_utf8_lossy(&spilled.stderr)
    );
    let descriptor: Value = serde_json::from_slice(&spilled.stdout).unwrap();
    assert_eq!(descriptor["delivery"], "file");
    assert!(descriptor["maxLineBytes"].as_u64().unwrap() > 16_384);
    assert!(Path::new(descriptor["path"].as_str().unwrap()).is_file());
}

#[cfg(target_os = "linux")]
#[test]
fn recursive_inventory_does_not_retain_a_descriptor_per_directory() {
    let root = TempDir::new().unwrap();
    fs::write(
        root.path().join("Cargo.toml"),
        "[workspace]\nmembers = ['crates/**']\n",
    )
    .unwrap();
    // More members than the child descriptor budget expose retained identity handles.
    let member_count = 192;
    for member in 0..member_count {
        let directory = root.path().join("crates").join(format!("member-{member}"));
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            directory.join("Cargo.toml"),
            format!("[package]\nname = 'member-{member}'\n"),
        )
        .unwrap();
    }

    // Limit only the child: its budget permits normal startup but not one handle per member.
    let output = Command::new("/bin/sh")
        .args(["-c", "ulimit -n 64 && exec \"$@\"", "inventory-test"])
        .arg(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["cargo", "inventory"])
        .current_dir(root.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let inventory: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        inventory["memberManifests"].as_array().unwrap().len(),
        member_count
    );
}

mod timestamp {
    use std::ffi::OsString;
    use std::fs;
    use std::io;
    use std::path::Path;
    use std::time::Duration;

    use jiff::Timestamp;
    use ohno::AppError;
    use ss_ai::{Http, HttpResponse, Process, ProcessOutput};
    use ss_ai_runtime::Clock;
    use tempfile::TempDir;

    /// Supplies a deterministic scan time without provider or wall-clock access.
    struct FixedClock;

    impl Clock for FixedClock {
        fn now(&self) -> Timestamp {
            "2026-10-28T07:28:14Z".parse().unwrap()
        }

        fn wait(&self, _: Duration) -> Result<(), AppError> {
            panic!("A local scan must not wait")
        }
    }

    /// Rejects provider operations during local command routing.
    struct NoProvider;

    impl Process for NoProvider {
        fn execute(&self, _: &str, _: &[String], _: &[u8]) -> io::Result<ProcessOutput> {
            panic!("Local command help must not launch a provider")
        }
    }

    impl Http for NoProvider {
        fn send(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: Option<&[u8]>,
        ) -> Result<HttpResponse, ss_ai::HttpError> {
            panic!("Local command help must not contact a provider")
        }
    }

    #[test]
    fn scan_timestamp_comes_from_the_injected_clock() {
        let directory = TempDir::new().unwrap();
        let manifest = directory.path().join("Cargo.toml");
        fs::write(&manifest, "[workspace]\nmembers = []\n").unwrap();
        let output = ss_ai::run_cargo(
            &[
                OsString::from("cargo"),
                OsString::from("inventory"),
                OsString::from("--workspace-manifest"),
                manifest.into_os_string(),
            ],
            &FixedClock,
        )
        .unwrap();
        let result: serde_json::Value = serde_json::from_str(&output).unwrap();
        assert_eq!(
            result.get("scannedAt").and_then(serde_json::Value::as_str),
            Some("2026-10-28T07:28:14Z")
        );
    }

    #[test]
    fn borrowed_arguments_keep_the_original_executable_name_in_help() {
        let arguments = [
            OsString::from("custom-executable"),
            OsString::from("cargo"),
            OsString::from("inventory"),
            OsString::from("--help"),
        ];
        let local = arguments
            .first()
            .into_iter()
            .chain(arguments.iter().skip(2));
        let output = ss_ai::run_cargo(local, &FixedClock).unwrap();
        assert!(output.contains("custom-executable cargo inventory"));
    }

    #[test]
    fn both_dispatch_entry_points_preserve_the_executable_name() {
        let arguments = ["custom-executable", "cargo", "inventory", "--help"].map(OsString::from);
        let ordinary = ss_ai::run(&arguments, &NoProvider, &NoProvider, &FixedClock).unwrap();
        let with_directory = ss_ai::run_in(
            &arguments,
            &NoProvider,
            &NoProvider,
            &FixedClock,
            Path::new("unused"),
        )
        .unwrap();
        assert!(ordinary.contains("custom-executable cargo inventory"));
        assert_eq!(ordinary, with_directory);
    }
}
