//! Offline report-tool setup and locking contracts.

use std::cell::{Cell, RefCell};
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io;
#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use sha2::{Digest, Sha256};
use ss_ai_review_workflow::report_tools::{
    ReportTools, assert_ready, discover, install, readiness, tools_lock,
};
#[cfg(unix)]
use ss_ai_runtime::NativeProcess;
use ss_ai_runtime::{Clock, LockMode, Process, ProcessOutput, ResourceLock};
use tempfile::Builder;

/// Fails immediately if an uncontended fixture unexpectedly attempts a retry.
struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _duration: Duration) -> Result<(), AppError> {
        panic!("unexpected report-tool lock contention")
    }
}

/// Simulates npm and Puppeteer without downloading or executing installed tools.
struct Installer {
    browser: PathBuf,
    fail_browser: Cell<bool>,
    fail_discovery: Cell<bool>,
    fail_npm: Cell<bool>,
    omit_package: RefCell<Option<String>>,
    fail_system_operation: RefCell<Option<String>>,
    expected_old_tree: RefCell<Option<PathBuf>>,
    npm_calls: Cell<usize>,
    npm_program: RefCell<Option<String>>,
    browser_installs: Cell<usize>,
    npm_path: RefCell<Option<Vec<PathBuf>>>,
    system_calls: RefCell<Vec<Vec<String>>>,
}

impl Installer {
    /// Identifies the runtime supplied by the isolated fixture.
    fn expected_node_directory(&self) -> PathBuf {
        let variable = if cfg!(windows) {
            "NVM_SYMLINK"
        } else {
            "NVM_BIN"
        };
        env::var_os(variable)
            .map_or_else(|| self.browser.parent().unwrap().join("bin"), PathBuf::from)
    }
}

impl Process for Installer {
    fn execute(
        &self,
        program: &str,
        arguments: &[String],
        _input: &[u8],
    ) -> io::Result<ProcessOutput> {
        if arguments.first().is_some_and(|arg| arg == "-e") {
            assert_eq!(
                Path::new(program),
                self.expected_node_directory().join(if cfg!(windows) {
                    "node.exe"
                } else {
                    "node"
                })
            );
            if self.fail_discovery.get() {
                return Ok(ProcessOutput::new(
                    false,
                    Vec::new(),
                    b"browser discovery failure".to_vec(),
                ));
            }
            return Ok(ProcessOutput::new(
                true,
                self.browser.to_string_lossy().as_bytes().to_vec(),
                Vec::new(),
            ));
        }
        if arguments.first().is_some_and(|arg| arg == "-n") {
            self.system_calls.borrow_mut().push(arguments.to_vec());
            if self
                .fail_system_operation
                .borrow()
                .as_ref()
                .is_some_and(|operation| arguments.contains(operation))
            {
                return Ok(ProcessOutput::new(
                    false,
                    Vec::new(),
                    b"system package failure".to_vec(),
                ));
            }
            return Ok(ProcessOutput::new(true, Vec::new(), Vec::new()));
        }
        assert_eq!(
            Path::new(program),
            self.expected_node_directory()
                .join(if cfg!(windows) { "node.exe" } else { "node" })
        );
        self.browser_installs
            .set(self.browser_installs.get().checked_add(1).unwrap());
        if self.fail_browser.get() {
            return Ok(ProcessOutput::new(
                false,
                b"IncompleteInstallationError: chrome revision path: /cache/123/chrome-linux64/chrome"
                    .to_vec(),
                b"browser failure".to_vec(),
            ));
        }
        fs::write(&self.browser, b"browser")?;
        Ok(ProcessOutput::new(true, Vec::new(), Vec::new()))
    }

    fn execute_in(
        &self,
        program: &str,
        arguments: &[String],
        _input: &[u8],
        directory: &Path,
        path: Option<&OsStr>,
    ) -> io::Result<ProcessOutput> {
        *self.npm_program.borrow_mut() = Some(program.to_owned());
        *self.npm_path.borrow_mut() = path.map(|path| env::split_paths(path).collect());
        assert_eq!(
            arguments,
            [
                "ci",
                "--ignore-scripts",
                "--engine-strict",
                "--no-audit",
                "--no-fund"
            ]
        );
        assert!(path.is_some());
        assert_eq!(
            env::split_paths(path.unwrap()).next().unwrap(),
            self.expected_node_directory()
        );
        assert_eq!(fs::read_to_string(directory.join("package.json"))?, "{}");
        assert_eq!(
            fs::read_to_string(directory.join("package-lock.json"))?,
            r#"{"lockfileVersion":3}"#
        );
        if let Some(marker) = self.expected_old_tree.borrow().as_ref() {
            assert_eq!(fs::read_to_string(marker)?, "preserve");
        }
        self.npm_calls
            .set(self.npm_calls.get().checked_add(1).unwrap());
        if self.fail_npm.get() {
            return Ok(ProcessOutput::new(
                false,
                Vec::new(),
                b"npm failure".to_vec(),
            ));
        }
        for (name, content) in [
            ("node_modules/@mermaid-js/mermaid-cli/src/cli.js", ""),
            ("node_modules/puppeteer/install.mjs", ""),
            (
                "node_modules/puppeteer/package.json",
                r#"{"main":"lib/main.js"}"#,
            ),
            ("node_modules/puppeteer/lib/main.js", ""),
        ] {
            if self.omit_package.borrow().as_deref() != Some(name) {
                file(&directory.join(name), content);
            }
        }
        Ok(ProcessOutput::new(true, Vec::new(), Vec::new()))
    }

    fn execute_with_path(
        &self,
        program: &str,
        arguments: &[String],
        input: &[u8],
        path: &OsStr,
    ) -> io::Result<ProcessOutput> {
        assert!(env::split_paths(path).next().is_some());
        self.execute(program, arguments, input)
    }
}

/// Writes a minimal fixture without invoking package tools.
fn file(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// Runs the fixture in a separate process so PATH and nvm state do not race tests.
#[test]
#[cfg_attr(
    miri,
    ignore = "process isolation requires launching a child executable"
)]
fn offline_setup_and_retained_locks() {
    for (relative_path, node_from_nvm) in [(false, false), (true, false), (true, true)] {
        run_offline_setup(relative_path, node_from_nvm);
    }
}

/// Exercises both absolute and invocation-relative executable discovery.
fn run_offline_setup(relative_path: bool, node_from_nvm: bool) {
    // Canonicalize the Unix temp root so symlinked temp roots (e.g. /var -> /private/var)
    // match the child's physical working directory when resolving relative PATH entries.
    #[cfg(unix)]
    let workspace = Builder::new()
        .prefix("ss-ai-report-tools-")
        .tempdir_in(fs::canonicalize(env::temp_dir()).unwrap())
        .unwrap();
    #[cfg(not(unix))]
    let workspace = Builder::new()
        .prefix("ss-ai-report-tools-")
        .tempdir()
        .unwrap();
    let bin = workspace.path().join("bin");
    let executable = |name: &str| {
        if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_owned()
        }
    };
    let names = if node_from_nvm {
        &["pandoc", "sudo", "apt-get"][..]
    } else {
        &["node", "pandoc", "sudo", "apt-get"][..]
    };
    for name in names {
        let path = bin.join(executable(name));
        file(&path, "");
        #[cfg(unix)]
        {
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
    file(&bin.join(npm), "");
    let path = if relative_path {
        PathBuf::from("bin")
    } else {
        bin
    };
    let mut command = Command::new(env::current_exe().unwrap());
    command
        .args(["--exact", "offline_child", "--ignored", "--nocapture"])
        .env("REPORT_TOOLS_TEST_ROOT", workspace.path())
        .current_dir(workspace.path())
        .env("PATH", &path)
        .env_remove("NVM_BIN")
        .env_remove("NVM_SYMLINK")
        .env_remove("NVM_DIR");
    if node_from_nvm {
        let runtime = workspace.path().join("node-runtime");
        file(&runtime.join(executable("node")), "");
        #[cfg(unix)]
        fs::set_permissions(
            runtime.join(executable("node")),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let variable = if cfg!(windows) {
            "NVM_SYMLINK"
        } else {
            "NVM_BIN"
        };
        command.env(variable, runtime);
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if String::from_utf8_lossy(&output.stderr).contains("Unreadable manifest check skipped") {
        eprintln!("{}", String::from_utf8_lossy(&output.stderr));
    }
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
}

/// Exercises installation and discovery with an offline process fixture.
///
/// The fixture simulates package and browser installation while conflicting
/// lock attempts verify that setup and readiness retain their respective locks.
/// Cache identity follows the active lockfile; failed repairs preserve the old
/// tree, and approved system setup forwards the browser's dependency relations.
/// See `skills/ss-review/docs/implementation.md`, "Report tools".
#[test]
#[ignore = "launched by offline_setup_and_retained_locks with an isolated environment"]
fn offline_child() {
    let root = PathBuf::from(env::var_os("REPORT_TOOLS_TEST_ROOT").unwrap());
    let skill = root.join("skill");
    let tools_dir = root.join("tools");
    let original_path = env::var_os("PATH");
    let original_directory = env::current_dir().unwrap();
    file(&skill.join("tools/package.json"), "{}");
    file(
        &skill.join("tools/package-lock.json"),
        r#"{"lockfileVersion":3}"#,
    );
    let process = Installer {
        browser: root.join("browser"),
        fail_browser: Cell::new(false),
        fail_discovery: Cell::new(false),
        fail_npm: Cell::new(false),
        omit_package: RefCell::new(None),
        fail_system_operation: RefCell::new(None),
        expected_old_tree: RefCell::new(None),
        npm_calls: Cell::new(0),
        npm_program: RefCell::new(None),
        browser_installs: Cell::new(0),
        npm_path: RefCell::new(None),
        system_calls: RefCell::new(Vec::new()),
    };
    let clock = FixedClock;
    let guard = tools_lock(&tools_dir, LockMode::Shared, &clock).unwrap();
    let initial =
        assert_initial_discovery_and_absent_pandoc(&root, &skill, &tools_dir, &process, &guard);
    if !initial.host_supported {
        drop(guard);
        exercise_unsupported_host(&initial, &skill, &tools_dir, &process, &clock);
        return;
    }
    assert_readiness_before_install(&initial, &skill, &tools_dir, &process, &clock);
    drop(guard);
    let installed = install(
        &skill,
        &tools_dir,
        &process,
        &clock,
        false,
        |tools, _guard| {
            assert!(tools.missing.is_empty());
            assert!(
                ResourceLock::try_open(&tools_dir.join("installation"), LockMode::Shared)
                    .unwrap()
                    .is_none()
            );
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(process.npm_calls.get(), 1);
    #[cfg(unix)]
    exercise_unreadable_manifest(&skill, &tools_dir, &process, &clock, &installed);
    check_npm_environment(&process, &root);
    exercise_discovery_failures(&skill, &tools_dir, &process, &clock, &installed);
    let another_skill = root.join("other-skill");
    file(
        &another_skill.join("tools/package-lock.json"),
        r#"{"lockfileVersion":3}"#,
    );
    let guard = tools_lock(&tools_dir, LockMode::Shared, &clock).unwrap();
    assert_eq!(
        discover(&another_skill, &tools_dir, &process, &guard)
            .unwrap()
            .mermaid,
        installed.mermaid
    );
    file(&another_skill.join("tools/package-lock.json"), "{}");
    assert_ne!(
        discover(&another_skill, &tools_dir, &process, &guard)
            .unwrap()
            .mermaid,
        installed.mermaid
    );
    drop(guard);
    readiness(&skill, &tools_dir, &process, &clock, |tools, _guard| {
        assert!(tools.missing.is_empty());
        assert!(
            ResourceLock::try_open(&tools_dir.join("installation"), LockMode::Exclusive)
                .unwrap()
                .is_none()
        );
        Ok(())
    })
    .unwrap();
    let installed_mermaid = installed.mermaid.as_ref().unwrap();
    let old_marker = installed_mermaid.parent().unwrap().join("old-tree");
    file(&old_marker, "preserve");
    fs::remove_file(installed_mermaid).unwrap();
    process.fail_browser.set(true);
    let error = install(&skill, &tools_dir, &process, &clock, false, |_, _| {
        panic!("failed setup must not probe")
    })
    .unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::Io
    );
    assert_eq!(fs::read_to_string(&old_marker).unwrap(), "preserve");
    assert_eq!(process.npm_calls.get(), 2);
    process.fail_browser.set(false);
    process.fail_npm.set(true);
    install(&skill, &tools_dir, &process, &clock, false, |_, _| {
        panic!("failed setup must not probe")
    })
    .unwrap_err();
    assert!(old_marker.is_file());
    assert_eq!(env::var_os("PATH"), original_path);
    assert_eq!(env::current_dir().unwrap(), original_directory);
    process.fail_npm.set(false);
    exercise_repairs(&skill, &tools_dir, &process, &clock, &installed);
    exercise_incomplete_first_install(&skill, &root.join("first-install"), &process, &clock);
    #[cfg(target_os = "linux")]
    {
        process.system_calls.borrow_mut().clear();
        file(
            &root.join("deb.deps"),
            "libnss3 (>= 3.35)\nlibasound2 | libasound2t64\n",
        );
        install(&skill, &tools_dir, &process, &clock, true, |_, _| Ok(())).unwrap();
        let calls = process.system_calls.borrow();
        assert_eq!(calls.len(), 3);
        assert_eq!(
            calls.get(1).unwrap().last().unwrap(),
            "libnss3 (>= 3.35), libasound2 | libasound2t64"
        );
        assert_eq!(calls.get(2).unwrap().last().unwrap(), "fonts-liberation");
        drop(calls);
        exercise_system_failures(&skill, &tools_dir, &process, &clock, &root);
    }
    #[cfg(not(target_os = "linux"))]
    install(&skill, &tools_dir, &process, &clock, true, |_, _| Ok(())).unwrap_err();
}

/// Verifies discovery diagnostics and temporarily absent Pandoc.
fn assert_initial_discovery_and_absent_pandoc(
    root: &Path,
    skill: &Path,
    tools_dir: &Path,
    process: &Installer,
    guard: &ResourceLock,
) -> ReportTools {
    let initial = discover(skill, tools_dir, process, guard).unwrap();
    assert!(initial.node.as_ref().unwrap().is_absolute());
    assert!(initial.pandoc.is_some());
    assert!(initial.mermaid.is_none());
    let host_supported = matches!(
        (env::consts::OS, env::consts::ARCH),
        ("windows" | "macos", "x86_64" | "aarch64") | ("linux", "x86_64")
    );
    assert_eq!(initial.host_supported, host_supported);
    assert!(initial.missing.contains(&"mermaid-cli".to_owned()));
    if !initial.host_supported {
        return initial;
    }

    let pandoc = root.join("bin").join(if cfg!(windows) {
        "pandoc.exe"
    } else {
        "pandoc"
    });
    fs::remove_file(&pandoc).unwrap();
    let without_pandoc = discover(skill, tools_dir, process, guard).unwrap();
    assert!(without_pandoc.pandoc.is_none());
    assert!(without_pandoc.missing.contains(&"pandoc".to_owned()));
    file(&pandoc, "");
    #[cfg(unix)]
    fs::set_permissions(&pandoc, fs::Permissions::from_mode(0o755)).unwrap();
    initial
}

/// Verifies missing tools fail readiness without acquiring installation ownership.
fn assert_readiness_before_install(
    initial: &ReportTools,
    skill: &Path,
    tools_dir: &Path,
    process: &Installer,
    clock: &FixedClock,
) {
    let before_approval = assert_ready(initial, false).unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&before_approval),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    let after_approval = assert_ready(initial, true).unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&after_approval),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    let not_ready = readiness(skill, tools_dir, process, clock, |_, _| {
        panic!("missing dependencies must not probe")
    })
    .unwrap();
    assert!(not_ready.missing.contains(&"mermaid-cli".to_owned()));
    assert!(
        ResourceLock::try_open(&tools_dir.join("installation"), LockMode::Exclusive)
            .unwrap()
            .is_none()
    );
}

/// Verifies complete offline fixtures are diagnosed but never probed or installed.
fn exercise_unsupported_host(
    initial: &ReportTools,
    skill: &Path,
    tools_dir: &Path,
    process: &Installer,
    clock: &FixedClock,
) {
    assert!(
        initial
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.contains("does not support host"))
    );
    let lockfile = fs::read(skill.join("tools/package-lock.json")).unwrap();
    let directory = tools_dir.join(format!("mermaid-{:x}", Sha256::digest(lockfile)));
    for (name, content) in [
        ("node_modules/@mermaid-js/mermaid-cli/src/cli.js", ""),
        ("node_modules/puppeteer/install.mjs", ""),
        (
            "node_modules/puppeteer/package.json",
            r#"{"main":"lib/main.js"}"#,
        ),
        ("node_modules/puppeteer/lib/main.js", ""),
    ] {
        file(&directory.join(name), content);
    }
    file(&process.browser, "");

    let readiness = readiness(skill, tools_dir, process, clock, |_, _| {
        panic!("unsupported hosts must not probe complete tools")
    })
    .unwrap();
    assert!(!readiness.host_supported);
    assert!(readiness.missing.is_empty());
    let error = install(skill, tools_dir, process, clock, false, |_, _| {
        panic!("unsupported hosts must reject installation")
    })
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Chrome for Testing build does not support host")
    );
    assert_eq!(process.npm_calls.get(), 0);
}

/// Checks that broken packages and missing browsers are reported as unavailable.
fn exercise_discovery_failures(
    skill: &Path,
    tools_dir: &Path,
    process: &Installer,
    clock: &FixedClock,
    installed: &ReportTools,
) {
    // The executable is inside the Mermaid package beneath node_modules;
    // Puppeteer is a sibling package in that same node_modules directory.
    let puppet = installed
        .mermaid
        .as_ref()
        .unwrap()
        .ancestors()
        .nth(4)
        .unwrap()
        .join("puppeteer");
    let manifest = puppet.join("package.json");
    file(&manifest, "{broken");
    let guard = tools_lock(tools_dir, LockMode::Shared, clock).unwrap();
    assert!(
        discover(skill, tools_dir, process, &guard)
            .unwrap()
            .missing
            .contains(&"mermaid-cli".to_owned())
    );
    file(&manifest, r#"{"main":"lib/main.js"}"#);
    process.fail_discovery.set(true);
    let discovery = discover(skill, tools_dir, process, &guard).unwrap();
    assert!(discovery.missing.contains(&"mermaid-browser".to_owned()));
    assert!(
        discovery
            .diagnostics
            .join(" ")
            .contains("browser discovery failure")
    );

    process.fail_discovery.set(false);
    fs::remove_file(&process.browser).unwrap();
    let absent = discover(skill, tools_dir, process, &guard).unwrap();
    assert!(absent.missing.contains(&"mermaid-browser".to_owned()));
    assert!(absent.browser.is_none());
    assert!(!absent.diagnostics.is_empty());
    file(&process.browser, "browser");
    drop(guard);
}

/// Confirms npm receives the selected runtime and absolute executable search paths.
fn check_npm_environment(process: &Installer, root: &Path) {
    let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
    let node_from_nvm = env::var_os("NVM_BIN").is_some() || env::var_os("NVM_SYMLINK").is_some();
    if node_from_nvm {
        // Without npm beside the selected runtime, the process resolves it on PATH.
        assert_eq!(process.npm_program.borrow().as_deref(), Some("npm"));
    } else {
        assert_eq!(
            Path::new(process.npm_program.borrow().as_ref().unwrap()),
            root.join("bin").join(npm)
        );
    }
    let npm_path = process.npm_path.borrow();
    let npm_entries = npm_path.as_ref().unwrap();
    assert!(npm_entries.iter().all(|entry| entry.is_absolute()));
    assert!(npm_entries.contains(&root.join("bin")));
}

/// Prevents incomplete npm output from publishing even on a first install.
fn exercise_incomplete_first_install(
    skill: &Path,
    tools_dir: &Path,
    process: &Installer,
    clock: &FixedClock,
) {
    let guard = tools_lock(tools_dir, LockMode::Shared, clock).unwrap();
    // The lockfile selects the same Mermaid cache directory used by discovery.
    let lockfile = fs::read(skill.join("tools/package-lock.json")).unwrap();
    let destination = tools_dir.join(format!("mermaid-{:x}", Sha256::digest(lockfile)));
    drop(guard);
    let browser_installs = process.browser_installs.get();
    *process.omit_package.borrow_mut() = Some("node_modules/puppeteer/lib/main.js".to_owned());
    let _error = install(skill, tools_dir, process, clock, false, |_, _| {
        panic!("incomplete first installation must not probe")
    })
    .unwrap_err();
    *process.omit_package.borrow_mut() = None;

    assert!(!destination.exists());
    assert_eq!(process.browser_installs.get(), browser_installs);
    assert!(fs::read_dir(tools_dir).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".mermaid-")
    }));
}

/// Keeps unreadable manifests distinct from repairable malformed manifests.
#[cfg(unix)]
fn exercise_unreadable_manifest(
    skill: &Path,
    tools_dir: &Path,
    process: &Installer,
    clock: &FixedClock,
    installed: &ReportTools,
) {
    // Puppeteer is a sibling of the Mermaid package under node_modules.
    let manifest = installed
        .mermaid
        .as_ref()
        .unwrap()
        .ancestors()
        .nth(4)
        .unwrap()
        .join("puppeteer/package.json");
    let permissions = fs::metadata(&manifest).unwrap().permissions();
    fs::set_permissions(&manifest, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&manifest).is_ok() {
        fs::set_permissions(&manifest, permissions).unwrap();
        eprintln!(
            "Unreadable manifest check skipped: filesystem permits reading without mode bits"
        );
        return;
    }

    let calls = process.npm_calls.get();
    let guard = tools_lock(tools_dir, LockMode::Shared, clock).unwrap();
    let discovery = discover(skill, tools_dir, process, &guard);
    drop(guard);
    let installation = install(skill, tools_dir, process, clock, false, |_, _| {
        panic!("unreadable manifest must not probe")
    });
    fs::set_permissions(&manifest, permissions).unwrap();

    assert_eq!(
        ss_ai_runtime::classification(&discovery.unwrap_err()),
        ss_ai_runtime::ErrorKind::Io
    );
    assert_eq!(
        ss_ai_runtime::classification(&installation.unwrap_err()),
        ss_ai_runtime::ErrorKind::Io
    );
    assert_eq!(process.npm_calls.get(), calls);
}

/// Checks repair, failed publication and process-environment isolation.
fn exercise_repairs(
    skill: &Path,
    tools_dir: &Path,
    process: &Installer,
    clock: &FixedClock,
    installed: &ReportTools,
) {
    // The executable is nested beneath node_modules in the published installation root.
    let directory = installed
        .mermaid
        .as_ref()
        .unwrap()
        .ancestors()
        .nth(5)
        .unwrap();
    let manifest = directory.join("node_modules/puppeteer/package.json");
    let marker = directory.join("old-tree");
    let original_path = env::var_os("PATH");
    let original_directory = env::current_dir().unwrap();

    for missing in [
        "node_modules/@mermaid-js/mermaid-cli/src/cli.js",
        "node_modules/puppeteer/install.mjs",
        "node_modules/puppeteer/package.json",
        "node_modules/puppeteer/lib/main.js",
    ] {
        // The published tree remains available when npm claims success but
        // omits a required entry; no partial replacement may be published.
        fs::remove_file(directory.join(missing))
            .unwrap_or_else(|error| assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}"));
        file(&marker, "preserve");
        *process.expected_old_tree.borrow_mut() = Some(marker.clone());
        *process.omit_package.borrow_mut() = Some(missing.to_owned());
        install(skill, tools_dir, process, clock, false, |_, _| {
            panic!("incomplete npm output must not probe")
        })
        .unwrap_err();
        assert_eq!(fs::read_to_string(&marker).unwrap(), "preserve");
        *process.omit_package.borrow_mut() = None;
        install(skill, tools_dir, process, clock, false, |_, _| Ok(())).unwrap();
        assert!(!marker.exists());
        *process.expected_old_tree.borrow_mut() = None;
    }

    for invalid in [
        "",
        " ",
        r#"{"main":"#,
        "null",
        "[]",
        r#""text""#,
        "3",
        "false",
        "{}",
        r#"{"main":[]}"#,
        r#"{"main":""}"#,
    ] {
        file(&manifest, invalid);
        let calls = process.npm_calls.get();
        install(skill, tools_dir, process, clock, false, |_, _| Ok(())).unwrap();
        assert_eq!(process.npm_calls.get(), calls.checked_add(1).unwrap());
    }

    let calls = process.npm_calls.get();
    file(&marker, "preserve");
    fs::remove_file(&process.browser).unwrap();
    process.fail_browser.set(true);
    install(skill, tools_dir, process, clock, false, |_, _| {
        panic!("failed browser repair must not probe")
    })
    .unwrap_err();
    assert_eq!(fs::read_to_string(&marker).unwrap(), "preserve");
    process.fail_browser.set(false);
    install(skill, tools_dir, process, clock, false, |_, _| Ok(())).unwrap();
    assert_eq!(process.npm_calls.get(), calls);
    assert_eq!(fs::read_to_string(&marker).unwrap(), "preserve");
    assert_eq!(env::var_os("PATH"), original_path);
    assert_eq!(env::current_dir().unwrap(), original_directory);
}

/// Checks that metadata and package failures stop before a success probe.
#[cfg(target_os = "linux")]
fn exercise_system_failures(
    skill: &Path,
    tools_dir: &Path,
    process: &Installer,
    clock: &FixedClock,
    root: &Path,
) {
    let metadata = root.join("deb.deps");
    for content in [None, Some(" \n")] {
        if let Some(content) = content {
            file(&metadata, content);
        } else {
            fs::remove_file(&metadata).unwrap();
        }
        process.system_calls.borrow_mut().clear();
        install(skill, tools_dir, process, clock, true, |_, _| {
            panic!("missing dependency metadata must not probe")
        })
        .unwrap_err();
        assert!(process.system_calls.borrow().is_empty());
    }

    file(&metadata, "libnss3\n");
    for program in ["sudo", "apt-get"] {
        let executable = root.join("bin").join(program);
        fs::remove_file(&executable).unwrap();
        process.system_calls.borrow_mut().clear();
        let error = install(skill, tools_dir, process, clock, true, |_, _| {
            panic!("missing system tool must not probe")
        })
        .unwrap_err();
        assert_eq!(
            ss_ai_runtime::classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );

        assert!(process.system_calls.borrow().is_empty());
        file(&executable, "");
        fs::set_permissions(executable, fs::Permissions::from_mode(0o755)).unwrap();
    }

    for (operation, expected_calls) in [("update", 1), ("satisfy", 2), ("install", 3)] {
        process.system_calls.borrow_mut().clear();
        *process.fail_system_operation.borrow_mut() = Some(operation.to_owned());
        install(skill, tools_dir, process, clock, true, |_, _| {
            panic!("failed system setup must not probe")
        })
        .unwrap_err();
        assert_eq!(process.system_calls.borrow().len(), expected_calls);
    }
    *process.fail_system_operation.borrow_mut() = None;
}

/// Resolves the nvm default through its own alias implementation.
#[cfg(unix)]
#[test]
#[cfg_attr(
    miri,
    ignore = "process isolation requires launching a child executable"
)]
fn nvm_default_is_resolved_without_shell_interpolation() {
    let workspace = Builder::new()
        .prefix("ss-ai-report-nvm-")
        .tempdir()
        .unwrap();
    let bin = workspace.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    symlink("/bin/sh", bin.join("sh")).unwrap();
    let nvm = workspace.path().join("nvm 'quoted' $path");
    file(
        &nvm.join("nvm.sh"),
        r#"if [ "$1" != '--no-use' ]; then return 1; fi
nvm() {
    if [ "$#" -ne 2 ] || [ "$1" != 'which' ] || [ "$2" != 'default' ]; then return 1; fi
    printf '%s\n' "$NVM_DIR/versions/node/default/bin/node"
}
"#,
    );
    file(&nvm.join("versions/node/default/bin/node"), "");
    file(
        &workspace.path().join("skill/tools/package-lock.json"),
        "{}",
    );
    let output = Command::new(env::current_exe().unwrap())
        .args(["--exact", "nvm_child", "--ignored", "--nocapture"])
        .env("REPORT_TOOLS_TEST_ROOT", workspace.path())
        .env("NVM_DIR", &nvm)
        .env("PATH", &bin)
        .env_remove("NVM_BIN")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    let active = Command::new(env::current_exe().unwrap())
        .args(["--exact", "nvm_child", "--ignored", "--nocapture"])
        .env("REPORT_TOOLS_TEST_ROOT", workspace.path())
        .env("NVM_DIR", &nvm)
        .env("NVM_BIN", workspace.path().join("stale-active-runtime"))
        .env("PATH", &bin)
        .output()
        .unwrap();
    assert!(
        active.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&active.stdout),
        String::from_utf8_lossy(&active.stderr)
    );
    assert!(String::from_utf8_lossy(&active.stdout).contains("1 passed"));
}

/// Discovers XDG and home nvm fallbacks without depending on a platform shell.
#[test]
#[cfg_attr(
    miri,
    ignore = "process isolation requires launching a child executable"
)]
fn nvm_fallback_directory_uses_xdg_then_home() {
    for location in ["xdg", "home"] {
        let workspace = Builder::new()
            .prefix("ss-ai-report-nvm-fallback-")
            .tempdir()
            .unwrap();
        let home = workspace.path().join("home directory");
        let xdg = workspace.path().join("xdg directory");
        let expected = if location == "xdg" {
            xdg.join("nvm")
        } else {
            home.join(".nvm")
        };
        file(&expected.join("nvm.sh"), "");
        let mut command = Command::new(env::current_exe().unwrap());
        command
            .args(["--exact", "nvm_fallback_child", "--ignored", "--nocapture"])
            .env("REPORT_TOOLS_NVM_EXPECTED", &expected)
            .env("HOME", &home)
            .env_remove("NVM_DIR");
        if location == "xdg" {
            command.env("XDG_CONFIG_HOME", &xdg);
        } else {
            command.env_remove("XDG_CONFIG_HOME");
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{location}\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }
}

/// Preserves explicit nvm selection and rejects every unusable default reply.
#[cfg(unix)]
#[test]
#[cfg_attr(
    miri,
    ignore = "process isolation requires launching a child executable"
)]
fn nvm_default_failures_do_not_fall_through() {
    for scenario in [
        "missing-shell",
        "explicit-missing",
        "empty",
        "not-applicable",
        "relative",
        "missing-absolute",
        "failure",
    ] {
        let workspace = Builder::new()
            .prefix("ss-ai-report-nvm-error-")
            .tempdir()
            .unwrap();
        let bin = workspace.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        if scenario != "missing-shell" {
            let shell = bin.join("sh");
            file(&shell, "");
            fs::set_permissions(shell, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let home = workspace.path().join("home");
        file(&home.join(".nvm/nvm.sh"), "");
        file(&home.join(".nvm/versions/node/node"), "");
        let nvm = if scenario == "explicit-missing" {
            workspace.path().join("explicit-missing")
        } else {
            workspace.path().join("nvm")
        };
        if scenario != "explicit-missing" {
            file(&nvm.join("nvm.sh"), "");
            file(&nvm.join("versions/node/node"), "");
        }
        file(
            &workspace.path().join("skill/tools/package-lock.json"),
            "{}",
        );
        let output = Command::new(env::current_exe().unwrap())
            .args(["--exact", "nvm_error_child", "--ignored", "--nocapture"])
            .env("REPORT_TOOLS_TEST_ROOT", workspace.path())
            .env("REPORT_TOOLS_NVM_SCENARIO", scenario)
            .env("NVM_DIR", &nvm)
            .env("HOME", &home)
            .env("PATH", &bin)
            .env_remove("NVM_BIN")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{scenario}\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }
}

/// Records the discovery value's compatibility with panic-catching callers.
#[test]
fn report_tools_are_unwind_safe() {
    fn assert_traits<T: UnwindSafe + RefUnwindSafe>() {}
    assert_traits::<ReportTools>();
}

/// Formats discovery diagnostics without requiring an installed toolchain.
#[test]
fn report_tools_debug_formatting() {
    let tools = ReportTools::new(
        Some(PathBuf::from("pandoc")),
        None,
        Some(PathBuf::from("mermaid")),
        None,
        true,
        vec!["browser".to_owned()],
        vec!["browser discovery failed".to_owned()],
    );
    _ = format!("{tools:?}");
}

/// Supplies each unsupported nvm response through the process boundary.
#[cfg(unix)]
struct NvmReply {
    scenario: String,
    nvm: PathBuf,
}

#[cfg(unix)]
impl Process for NvmReply {
    fn execute(
        &self,
        _program: &str,
        _arguments: &[String],
        _input: &[u8],
    ) -> io::Result<ProcessOutput> {
        let missing_node = self.nvm.join("missing-node");
        let (success, stdout, stderr) = match self.scenario.as_str() {
            "empty" => (true, "", ""),
            "not-applicable" => (true, "N/A", ""),
            "relative" => (true, "relative-node", ""),
            "missing-absolute" => (
                true,
                missing_node
                    .to_str()
                    .expect("temporary fixture path is UTF-8"),
                "",
            ),
            "failure" => (false, "", "version unavailable"),
            scenario => panic!("unexpected nvm reply scenario: {scenario}"),
        };
        Ok(ProcessOutput::new(
            success,
            stdout.as_bytes().to_vec(),
            stderr.as_bytes().to_vec(),
        ))
    }
}

/// Checks that the resolved runtime belongs to the explicit nvm directory.
#[cfg(unix)]
#[test]
#[ignore = "launched by nvm_default_is_resolved_without_shell_interpolation"]
fn nvm_child() {
    let root = PathBuf::from(env::var_os("REPORT_TOOLS_TEST_ROOT").unwrap());
    let nvm = PathBuf::from(env::var_os("NVM_DIR").unwrap());
    let clock = FixedClock;
    let guard = tools_lock(&root.join("tools"), LockMode::Shared, &clock).unwrap();
    let tools = discover(
        &root.join("skill"),
        &root.join("tools"),
        &NativeProcess::new(&root),
        &guard,
    )
    .unwrap();
    assert_eq!(tools.node, Some(nvm.join("versions/node/default/bin/node")));
}

/// Checks fallback selection in an isolated environment.
#[test]
#[ignore = "launched by nvm_fallback_directory_uses_xdg_then_home"]
fn nvm_fallback_child() {
    assert_eq!(
        ss_ai_review_workflow::review_test_support::nvm_directory(),
        Some(PathBuf::from(
            env::var_os("REPORT_TOOLS_NVM_EXPECTED").unwrap()
        ))
    );
}

/// Checks POSIX-shell and explicit-root failures in an isolated child environment.
#[cfg(unix)]
#[test]
#[ignore = "launched by nvm_default_failures_do_not_fall_through"]
fn nvm_error_child() {
    let root = PathBuf::from(env::var_os("REPORT_TOOLS_TEST_ROOT").unwrap());
    let nvm = PathBuf::from(env::var_os("NVM_DIR").unwrap());
    let scenario = env::var("REPORT_TOOLS_NVM_SCENARIO").unwrap();
    let clock = FixedClock;
    let guard = tools_lock(&root.join("tools"), LockMode::Shared, &clock).unwrap();
    if scenario == "explicit-missing" {
        let tools = discover(
            &root.join("skill"),
            &root.join("tools"),
            &NvmReply { scenario, nvm },
            &guard,
        )
        .unwrap();
        assert!(tools.node.is_none());
        assert!(tools.missing.contains(&"node".to_owned()));
        return;
    }

    let error = discover(
        &root.join("skill"),
        &root.join("tools"),
        &NvmReply {
            scenario: scenario.clone(),
            nvm,
        },
        &guard,
    )
    .unwrap_err();
    if scenario == "missing-shell" {
        assert!(error.to_string().contains("POSIX shell"));
    } else if scenario == "failure" {
        assert!(error.to_string().contains("version unavailable"));
    } else {
        assert!(error.to_string().contains("did not return an installed"));
    }
}
