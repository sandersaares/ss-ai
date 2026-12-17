//! Discovers and installs the tools used to render review reports.

use std::any::type_name;
use std::env;
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use ss_ai_runtime::{Clock, LockMode, Process, ResourceLock, caused_by, fail, rename_directory};
use tempfile::Builder;

/// Matches the portable release selected by the report skill.
const PANDOC_VERSION: &str = "3.11";

/// Paths and diagnostics from discovery, without claiming rendering works.
#[derive(Serialize)]
#[non_exhaustive]
pub struct ReportTools {
    /// Pandoc on PATH or the pinned user-local executable, when verified.
    pub pandoc: Option<PathBuf>,
    /// Selected Node.js runtime, if available.
    pub node: Option<PathBuf>,
    /// Entry point in the lockfile-addressed Mermaid installation, when ready.
    pub mermaid: Option<PathBuf>,
    /// Puppeteer's configured browser executable.
    pub browser: Option<PathBuf>,
    /// Whether the pinned browser supports the current host.
    #[serde(rename = "hostSupported")]
    pub host_supported: bool,
    /// Tools which require installation or repair.
    pub missing: Vec<String>,
    /// Browser discovery details retained for diagnosis.
    pub diagnostics: Vec<String>,
}

impl fmt::Debug for ReportTools {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("pandoc", &self.pandoc)
            .field("node", &self.node)
            .field("mermaid", &self.mermaid)
            .field("browser", &self.browser)
            .field("host_supported", &self.host_supported)
            .field("missing_count", &self.missing.len())
            .field("diagnostics_count", &self.diagnostics.len())
            .finish()
    }
}

impl ReportTools {
    /// Supplies discovered paths for a rendering boundary.
    #[must_use]
    #[inline]
    pub fn new(
        pandoc: Option<PathBuf>,
        node: Option<PathBuf>,
        mermaid: Option<PathBuf>,
        browser: Option<PathBuf>,
        host_supported: bool,
        missing: Vec<String>,
        diagnostics: Vec<String>,
    ) -> Self {
        Self {
            pandoc,
            node,
            mermaid,
            browser,
            host_supported,
            missing,
            diagnostics,
        }
    }
}

/// Resolves the user-local storage shared by skill checkouts.
pub fn tools_directory() -> Result<PathBuf, AppError> {
    let root = env::var_os("LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| nonempty_env("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Cannot determine user-local report tool storage",
            )
        })?;
    Ok(root.join("ss-review").join("tools"))
}

/// Holds the shared installation resource throughout discovery and rendering.
pub fn tools_lock(
    tools_dir: &Path,
    mode: LockMode,
    clock: &dyn Clock,
) -> Result<ResourceLock, AppError> {
    ResourceLock::open(&tools_dir.join("installation"), mode, clock)
}

/// Discovers tools while the caller retains the installation resource lock.
pub fn discover(
    skill_root: &Path,
    tools_dir: &Path,
    process: &dyn Process,
    _guard: &ResourceLock,
) -> Result<ReportTools, AppError> {
    let directory = mermaid_directory(skill_root, tools_dir)?;
    let pandoc_candidate = find_on_path("pandoc").unwrap_or_else(|| {
        tools_dir
            .join(format!("pandoc-{PANDOC_VERSION}"))
            .join(executable_name("pandoc"))
    });
    let pandoc = pandoc_candidate.is_file().then_some(pandoc_candidate);
    let node = node_path(process)?;
    let mermaid_candidate = directory.join("node_modules/@mermaid-js/mermaid-cli/src/cli.js");
    let packages_ready = packages_ready(&directory)?;
    let mermaid = packages_ready.then_some(mermaid_candidate);
    let mut missing = Vec::new();
    let mut diagnostics = Vec::new();
    if pandoc.is_none() {
        missing.push("pandoc".to_owned());
    }
    if node.is_none() {
        missing.push("node".to_owned());
    }
    if mermaid.is_none() {
        missing.push("mermaid-cli".to_owned());
    }
    let mut browser = None;
    if let Some(node) = node.as_ref().filter(|_| packages_ready) {
        let arguments = vec![
            "-e".to_owned(),
            "require(process.argv[1]).executablePath().then(p => process.stdout.write(p))"
                .to_owned(),
            path_text(&directory.join("node_modules/puppeteer"))?,
        ];
        let result = process
            .execute(&path_text(node)?, &arguments, &[])
            .map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Cannot discover Puppeteer browser",
                    error,
                )
            })?;
        if result.success {
            let path = String::from_utf8(result.stdout).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Browser path is not UTF-8",
                    error,
                )
            })?;
            let path = PathBuf::from(path.trim_end_matches(['\r', '\n']));
            if !path.as_os_str().is_empty() {
                browser = Some(path);
            }
        } else {
            diagnostics.push(format!(
                "Browser discovery failed: {}",
                String::from_utf8_lossy(&result.stderr)
            ));
        }
        if !browser.as_ref().is_some_and(|path| path.is_file()) {
            missing.push("mermaid-browser".to_owned());
            if result.success {
                diagnostics.push(format!(
                    "Puppeteer's browser executable is absent: '{}'.",
                    browser
                        .as_ref()
                        .map_or_else(String::new, |path| path.display().to_string())
                ));
            }
            browser = None;
        }
    }
    let host_diagnostic = host_support_diagnostic(env::consts::OS, env::consts::ARCH);
    let host_supported = host_diagnostic.is_none();
    if let Some(diagnostic) = host_diagnostic {
        diagnostics.push(diagnostic);
    }
    Ok(ReportTools {
        pandoc,
        node,
        mermaid,
        browser,
        host_supported,
        missing,
        diagnostics,
    })
}

/// Checks discovery before a render, distinguishing consent from setup failures.
pub fn assert_ready(tools: &ReportTools, installation_attempted: bool) -> Result<(), AppError> {
    if !tools.host_supported {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!(
                "Report rendering is unavailable on this host. {}",
                tools.diagnostics.join("\n")
            ),
        ));
    }
    if tools.missing.is_empty() {
        return Ok(());
    }
    let action = if installation_attempted {
        "The approved installation did not provide all required tools; diagnose using report-tool-setup.md. Browser cache deletion requires separate approval."
    } else {
        "Ask the user for installation permission before retrying HTML rendering."
    };
    Err(fail(
        ss_ai_runtime::ErrorKind::InvalidInput,
        format!(
            "Missing report tools: {}. {action} {}",
            tools.missing.join(", "),
            tools.diagnostics.join("\n")
        ),
    ))
}

/// Discovers under a shared lock and probes the production renderer when complete.
pub fn readiness(
    skill_root: &Path,
    tools_dir: &Path,
    process: &dyn Process,
    clock: &dyn Clock,
    probe: impl FnOnce(&ReportTools, &ResourceLock) -> Result<(), AppError>,
) -> Result<ReportTools, AppError> {
    let guard = tools_lock(tools_dir, LockMode::Shared, clock)?;
    let tools = discover(skill_root, tools_dir, process, &guard)?;
    if tools.host_supported && tools.missing.is_empty() {
        probe(&tools, &guard)?;
    }
    Ok(tools)
}

/// Installs approved dependencies and probes rendering while retaining exclusion.
pub fn install(
    skill_root: &Path,
    tools_dir: &Path,
    process: &dyn Process,
    clock: &dyn Clock,
    install_browser_dependencies: bool,
    probe: impl FnOnce(&ReportTools, &ResourceLock) -> Result<(), AppError>,
) -> Result<ReportTools, AppError> {
    if let Some(diagnostic) = host_support_diagnostic(env::consts::OS, env::consts::ARCH) {
        return Err(fail(ss_ai_runtime::ErrorKind::InvalidInput, diagnostic));
    }
    if install_browser_dependencies && !cfg!(target_os = "linux") {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Browser system dependency installation requires Ubuntu or Debian Linux",
        ));
    }
    let guard = tools_lock(tools_dir, LockMode::Exclusive, clock)?;
    let tools = discover(skill_root, tools_dir, process, &guard)?;
    let node = tools.node.as_ref().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Install a supported Node.js LTS release (at least 22.12.0) with npm, then rerun setup",
        )
    })?;
    if tools.missing.iter().any(|name| name == "pandoc") {
        install_pandoc(tools_dir, process, clock)?;
    }
    install_mermaid(skill_root, tools_dir, node, process, clock)?;
    let installed = discover(skill_root, tools_dir, process, &guard)?;
    assert_ready(&installed, true)?;
    if install_browser_dependencies {
        install_system_dependencies(
            installed.browser.as_deref().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Browser path is missing",
                )
            })?,
            process,
        )?;
    }
    probe(&installed, &guard)?;
    Ok(installed)
}

/// Selects a cache by the exact dependency lock used by the active skill.
fn mermaid_directory(skill_root: &Path, tools_dir: &Path) -> Result<PathBuf, AppError> {
    let bytes = fs::read(skill_root.join("tools/package-lock.json")).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot read report dependency lockfile",
            error,
        )
    })?;
    Ok(tools_dir.join(format!("mermaid-{:x}", Sha256::digest(bytes))))
}

/// Checks package entry points and distinguishes missing files from read failures.
fn packages_ready(directory: &Path) -> Result<bool, AppError> {
    let puppet = directory.join("node_modules/puppeteer");
    if !package_file(&directory.join("node_modules/@mermaid-js/mermaid-cli/src/cli.js"))?
        || !package_file(&puppet.join("install.mjs"))?
        || !package_file(&puppet.join("package.json"))?
    {
        return Ok(false);
    }
    let manifest = fs::read(puppet.join("package.json")).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot read Puppeteer manifest",
            error,
        )
    })?;
    let Ok(manifest) = serde_json::from_slice::<Value>(&manifest) else {
        return Ok(false);
    };
    let Some(main) = manifest
        .get("main")
        .and_then(Value::as_str)
        .filter(|main| !main.trim().is_empty())
    else {
        return Ok(false);
    };
    package_file(&puppet.join(main))
}

/// Treats absent package files as repairable without hiding other I/O failures.
fn package_file(path: &Path) -> Result<bool, AppError> {
    match fs::metadata(path) {
        Ok(metadata) => Ok(metadata.is_file()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(caused_by(
            ss_ai_runtime::ErrorKind::Io,
            format!("Cannot inspect {}", path.display()),
            error,
        )
        .into()),
    }
}

/// Looks up a runtime without evaluating shell profiles or repository configuration.
fn node_path(process: &dyn Process) -> Result<Option<PathBuf>, AppError> {
    if let Some(path) = find_on_path("node") {
        return absolute_node(path).map(Some);
    }
    let variable = if cfg!(windows) {
        "NVM_SYMLINK"
    } else {
        "NVM_BIN"
    };
    if let Some(path) = nonempty_env(variable)
        .map(|path| PathBuf::from(path).join(executable_name("node")))
        .filter(|path| path.is_file())
    {
        return absolute_node(path).map(Some);
    }
    if cfg!(windows) {
        return Ok(None);
    }
    let Some(nvm) = nvm_directory() else {
        return Ok(None);
    };
    let shell = find_on_path("sh").ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "A POSIX shell is required to locate nvm's default Node.js",
        )
    })?;
    let arguments = vec![
        "-c".to_owned(),
        "export NVM_DIR=\"$1\"; set -- --no-use; . \"$NVM_DIR/nvm.sh\" >&2 && nvm which default"
            .to_owned(),
        "ss-review-node".to_owned(),
        path_text(&nvm)?,
    ];
    let path = run(process, &shell, &arguments)?;
    let path = String::from_utf8(path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "nvm returned a non-UTF-8 path",
            error,
        )
    })?;
    let path = PathBuf::from(path.trim_end_matches(['\r', '\n']));
    if !path.is_absolute() || !path.is_file() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!(
                "nvm did not return an installed absolute Node.js executable: '{}'",
                path.display()
            ),
        ));
    }
    Ok(Some(path))
}

/// Selects the configured nvm directory in documented precedence order.
pub(crate) fn nvm_directory() -> Option<PathBuf> {
    nonempty_env("NVM_DIR")
        .map(PathBuf::from)
        .or_else(|| nonempty_env("XDG_CONFIG_HOME").map(|path| PathBuf::from(path).join("nvm")))
        .or_else(|| nonempty_env("HOME").map(|path| PathBuf::from(path).join(".nvm")))
        .filter(|path| path.join("nvm.sh").is_file())
}

/// Keeps the selected runtime stable when npm runs from its staging directory.
fn absolute_node(path: PathBuf) -> Result<PathBuf, AppError> {
    std::path::absolute(path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot resolve Node.js executable path",
            error,
        )
        .into()
    })
}

/// Matches the shell's treatment of empty configuration variables as absent.
fn nonempty_env(name: &str) -> Option<OsString> {
    env::var_os(name).filter(|value| !value.is_empty())
}

/// Searches native executable locations in caller order.
fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    for directory in env::split_paths(&path) {
        let candidate = directory.join(executable_name(name));
        if executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Excludes non-executable Unix files from PATH selection.
fn executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        fs::metadata(path)
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// Uses the platform's native binary suffix.
fn executable_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    }
}

/// Rejects paths that cannot be passed through the process boundary faithfully.
fn path_text(path: &Path) -> Result<String, AppError> {
    path.to_str().map(str::to_owned).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Path is not UTF-8: {}", path.display()),
        )
    })
}

/// Retains the child's diagnostic when an invocation fails.
fn run(process: &dyn Process, program: &Path, arguments: &[String]) -> Result<Vec<u8>, AppError> {
    let output = process
        .execute(&path_text(program)?, arguments, &[])
        .map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                format!("Cannot run {}", program.display()),
                error,
            )
        })?;
    if !output.success {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            format!(
                "Report tool '{}' failed: {}",
                program.display(),
                String::from_utf8_lossy(&output.stderr)
            ),
        ));
    }
    Ok(output.stdout)
}

/// Installs a complete package tree before replacing any existing tree.
fn install_mermaid(
    skill_root: &Path,
    tools_dir: &Path,
    node: &Path,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let destination = mermaid_directory(skill_root, tools_dir)?;
    let staging = if packages_ready(&destination)? {
        None
    } else {
        Some(
            Builder::new()
                .prefix(".mermaid-")
                .tempdir_in(tools_dir)
                .map_err(|error| {
                    caused_by(
                        ss_ai_runtime::ErrorKind::Io,
                        "Cannot create Mermaid staging directory",
                        error,
                    )
                })?,
        )
    };
    let directory = staging
        .as_ref()
        .map_or(destination.as_path(), |staging| staging.path());
    let parent = node.parent().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Node path has no parent",
        )
    })?;
    let path = env::var_os("PATH").unwrap_or_default();
    let working_directory = env::current_dir().map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot resolve report setup working directory",
            error,
        )
    })?;
    // The child runs in staging, so resolve relative entries before changing its working directory.
    let path = env::join_paths(std::iter::once(parent.to_path_buf()).chain(
        env::split_paths(&path).map(|entry| {
            if entry.is_absolute() {
                entry
            } else {
                working_directory.join(entry)
            }
        }),
    ))
    .map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot construct npm PATH",
            error,
        )
    })?;
    if staging.is_some() {
        for name in ["package.json", "package-lock.json"] {
            fs::copy(skill_root.join("tools").join(name), directory.join(name)).map_err(
                |error| {
                    caused_by(
                        ss_ai_runtime::ErrorKind::Io,
                        "Cannot copy report dependency manifest",
                        error,
                    )
                },
            )?;
        }
        validate_staged_lockfile(&destination, fs::read(directory.join("package-lock.json")))?;
        // npm is paired with the selected runtime when available; the child gets
        // an isolated PATH and working directory rather than changing the process.
        let npm_name = if cfg!(windows) { "npm.cmd" } else { "npm" };
        let npm = parent.join(npm_name);
        let program = if npm.is_file() {
            path_text(&npm)?
        } else {
            "npm".to_owned()
        };
        let arguments = [
            "ci",
            "--ignore-scripts",
            "--engine-strict",
            "--no-audit",
            "--no-fund",
        ]
        .map(str::to_owned);
        let output = process
            .execute_in(&program, &arguments, &[], directory, Some(&path))
            .map_err(|error| caused_by(ss_ai_runtime::ErrorKind::Io, "Cannot launch npm", error))?;
        if !output.success {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Io,
                format!(
                    "Installing Mermaid CLI failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                ),
            ));
        }
        if !packages_ready(directory)? {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "The npm installation did not provide the required Mermaid and Puppeteer package files",
            ));
        }
    }
    let arguments = vec![path_text(
        &directory.join("node_modules/puppeteer/install.mjs"),
    )?];
    // Keep Puppeteer's configuration relative to the invocation directory.
    let output = process
        .execute_with_path(&path_text(node)?, &arguments, &[], &path)
        .map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot launch browser installer",
                error,
            )
        })?;
    if !output.success {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            format!(
                "Installing Mermaid's browser failed. stdout:\n{}\nstderr:\n{}. Follow report-tool-setup.md; browser cache deletion requires separate approval.",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        ));
    }
    if let Some(staging) = staging {
        publish_directory(staging.path(), &destination, tools_dir, clock)?;
    }
    Ok(())
}

/// Confirms the staged dependencies still match the selected installation.
fn validate_staged_lockfile(
    destination: &Path,
    copied: io::Result<Vec<u8>>,
) -> Result<(), AppError> {
    let copied = copied.map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot read staged dependency lockfile",
            error,
        )
    })?;
    if destination.file_name()
        != Some(OsString::from(format!("mermaid-{:x}", Sha256::digest(copied))).as_os_str())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "The skill dependency lockfile changed during setup",
        ));
    }
    Ok(())
}

/// Preserves the previous installation if replacement fails.
fn publish_directory(
    staging: &Path,
    destination: &Path,
    tools_dir: &Path,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let backup = Builder::new()
        .prefix(".mermaid-previous-")
        .tempdir_in(tools_dir)
        .map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot prepare installation backup",
                error,
            )
        })?;
    let previous = backup.path().join("previous");
    let had_previous = destination.try_exists().map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot inspect existing installation",
            error,
        )
    })?;
    if had_previous {
        rename_directory(destination, &previous, clock).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot retain existing installation",
                error,
            )
        })?;
    }
    if let Err(error) = rename_directory(staging, destination, clock) {
        if had_previous && let Err(restore) = rename_directory(&previous, destination, clock) {
            // Keep the old tree available for manual recovery if restoration fails.
            let retained = backup.keep();
            return Err(caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    format!(
                        "Cannot restore installation after publication failed: {error}; backup retained at {}",
                        retained.join("previous").display()
                    ),
                    restore,
                ).into());
        }
        return Err(caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot publish installation",
            error,
        )
        .into());
    }
    Ok(())
}

/// Installs browser system relations only after explicit opt-in.
fn install_system_dependencies(browser: &Path, process: &dyn Process) -> Result<(), AppError> {
    let metadata = browser
        .parent()
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Browser path has no parent",
            )
        })?
        .join("deb.deps");
    let text = fs::read_to_string(&metadata).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            format!(
                "Cannot read browser dependency metadata '{}'",
                metadata.display()
            ),
            error,
        )
    })?;
    let relations = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    if relations.is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Browser dependency metadata is empty",
        ));
    }
    let sudo = find_on_path("sudo").ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Browser system dependencies require noninteractive sudo",
        )
    })?;
    let apt = find_on_path("apt-get").ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Browser system dependencies require apt-get",
        )
    })?;
    let apt = path_text(&apt)?;
    for operation in [
        vec!["-n".to_owned(), apt.clone(), "update".to_owned()],
        vec![
            "-n".to_owned(),
            apt.clone(),
            "satisfy".to_owned(),
            "--yes".to_owned(),
            "--no-install-recommends".to_owned(),
            relations,
        ],
        vec![
            "-n".to_owned(),
            apt,
            "install".to_owned(),
            "--yes".to_owned(),
            "--no-install-recommends".to_owned(),
            "fonts-liberation".to_owned(),
        ],
    ] {
        run(process, &sudo, &operation)?;
    }
    Ok(())
}

/// Installs the pinned official portable archive on supported Windows hosts.
fn install_pandoc(
    tools_dir: &Path,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    // Windows 11 ARM64 runs the official Windows x64 Pandoc release through x64
    // emulation, matching Puppeteer's WIN64 Chrome for Testing support.
    if !supports_portable_pandoc(env::consts::OS, env::consts::ARCH) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!(
                "Install Pandoc {PANDOC_VERSION} or a compatible release supporting --syntax-highlighting, then rerun setup"
            ),
        ));
    }
    let curl = find_on_path("curl").ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "curl is required to download Pandoc",
        )
    })?;
    let tar = find_on_path("tar").ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "tar is required to extract Pandoc",
        )
    })?;
    let release = run(
        process,
        &curl,
        &[
            "--fail".into(),
            "--silent".into(),
            "--show-error".into(),
            "--location".into(),
            format!("https://api.github.com/repos/jgm/pandoc/releases/tags/{PANDOC_VERSION}"),
        ],
    )?;
    let release: Value = serde_json::from_slice(&release).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid Pandoc release metadata",
            error,
        )
    })?;
    let name = format!("pandoc-{PANDOC_VERSION}-windows-x86_64.zip");
    let mut matches = release
        .get("assets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|asset| asset.get("name").and_then(Value::as_str) == Some(name.as_str()));
    let asset = matches.next();
    if asset.is_none() || matches.next().is_some() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Pandoc release metadata did not identify a unique archive",
        ));
    }
    let asset = asset.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Missing Pandoc archive",
        )
    })?;
    let digest = asset
        .get("digest")
        .and_then(Value::as_str)
        .and_then(|value| value.strip_prefix("sha256:"))
        .filter(|value| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Pandoc archive SHA-256 digest is missing",
            )
        })?;
    let url = asset
        .get("browser_download_url")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Pandoc archive URL is missing",
            )
        })?;
    let archive = run(
        process,
        &curl,
        &[
            "--fail".into(),
            "--silent".into(),
            "--show-error".into(),
            "--location".into(),
            url.to_owned(),
        ],
    )?;
    if !format!("{:x}", Sha256::digest(&archive)).eq_ignore_ascii_case(digest) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Downloaded Pandoc archive does not match the release digest",
        ));
    }
    let staging = Builder::new()
        .prefix(".pandoc-")
        .tempdir_in(tools_dir)
        .map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot create Pandoc staging directory",
                error,
            )
        })?;
    let archive_path = staging.path().join("pandoc.zip");
    fs::write(&archive_path, archive).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot write Pandoc archive",
            error,
        )
    })?;
    run(
        process,
        &tar,
        &[
            "-xf".into(),
            path_text(&archive_path)?,
            "-C".into(),
            path_text(staging.path())?,
        ],
    )?;
    let executable = staging
        .path()
        .join(format!("pandoc-{PANDOC_VERSION}"))
        .join("pandoc.exe");
    if !executable.is_file() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "The Pandoc archive did not contain the expected executable",
        ));
    }
    let replacement = Builder::new()
        .prefix(".pandoc-ready-")
        .tempdir_in(tools_dir)
        .map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot create Pandoc installation",
                error,
            )
        })?;
    fs::copy(executable, replacement.path().join("pandoc.exe")).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot stage Pandoc executable",
            error,
        )
    })?;
    publish_directory(
        replacement.path(),
        &tools_dir.join(format!("pandoc-{PANDOC_VERSION}")),
        tools_dir,
        clock,
    )
}

/// Reports why the pinned browser cannot support a host, when applicable.
fn host_support_diagnostic(os: &str, arch: &str) -> Option<String> {
    let supported = matches!(
        (os, arch),
        ("windows" | "macos", "x86_64" | "aarch64") | ("linux", "x86_64")
    );
    if supported {
        None
    } else {
        Some(format!(
            "The pinned Chrome for Testing build does not support host {os}/{arch}. Use Windows x64 or Windows 11 ARM64, Linux x64, or macOS x64 or ARM64; otherwise continue with Markdown output."
        ))
    }
}

/// Identifies Windows hosts where the official portable Pandoc archive runs.
fn supports_portable_pandoc(os: &str, arch: &str) -> bool {
    matches!((os, arch), ("windows", "x86_64" | "aarch64"))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    /// The copied lockfile must match the identity selected before staging.
    #[test]
    fn staged_lockfile_must_match_selected_identity() {
        let selected = b"original lockfile";
        let destination = PathBuf::from(format!("mermaid-{:x}", Sha256::digest(selected)));
        validate_staged_lockfile(&destination, Ok(selected.to_vec())).unwrap();
        let _error =
            validate_staged_lockfile(&destination, Ok(b"changed lockfile".to_vec())).unwrap_err();
    }

    /// A failed staged read cannot be mistaken for a changed lockfile.
    #[test]
    fn staged_lockfile_read_failure_is_reported() {
        let error = validate_staged_lockfile(
            Path::new("mermaid-selected"),
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied")),
        )
        .unwrap_err();

        assert_eq!(
            ss_ai_runtime::classification(&error),
            ss_ai_runtime::ErrorKind::Io
        );
    }

    /// The host matrix follows the pinned Chrome for Testing downloads.
    #[test]
    fn host_support_accepts_windows_x64_arm64_and_linux_x64_and_rejects_linux_arm64() {
        for (os, arch) in [
            ("windows", "x86_64"),
            ("windows", "aarch64"),
            ("linux", "x86_64"),
            ("macos", "x86_64"),
            ("macos", "aarch64"),
        ] {
            assert!(host_support_diagnostic(os, arch).is_none());
        }
        let diagnostic = host_support_diagnostic("linux", "aarch64").unwrap();
        assert!(diagnostic.contains("linux/aarch64"));
        assert!(diagnostic.contains("Chrome for Testing"));
    }

    /// Windows ARM64 uses the official x64 Pandoc executable through emulation.
    #[test]
    fn portable_pandoc_supported_on_windows_x64_and_arm64() {
        assert!(supports_portable_pandoc("windows", "x86_64"));
        assert!(supports_portable_pandoc("windows", "aarch64"));
        assert!(!supports_portable_pandoc("linux", "x86_64"));
        assert!(!supports_portable_pandoc("macos", "aarch64"));
    }
}
