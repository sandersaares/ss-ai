//! Runs authentication CLIs without console encoding or shell payload coupling.

use std::env;
use std::ffi::OsStr;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

/// Provides an injectable byte-oriented boundary for authenticated provider CLIs.
///
/// Transport uses this for GitHub API calls and Azure OAuth discovery. Implement
/// it with a native launcher in the binary or recorded replies in tests; provider
/// interpretation belongs to transport, not to the launcher.
pub trait Process {
    /// Captures one completed invocation without interpreting its provider reply.
    ///
    /// Pass arguments separately and payload bytes on stdin. A child exit failure
    /// belongs in `ProcessOutput`; an I/O error represents a launch or pipe failure.
    fn execute(
        &self,
        program: &str,
        arguments: &[String],
        input: &[u8],
    ) -> io::Result<ProcessOutput>;

    /// Runs a tool in its own directory with a child-only PATH override.
    fn execute_in(
        &self,
        _program: &str,
        _arguments: &[String],
        _input: &[u8],
        _directory: &Path,
        _path: Option<&OsStr>,
    ) -> io::Result<ProcessOutput> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Execution with a working directory is unavailable",
        ))
    }

    /// Runs a tool in the invocation directory with a child-only PATH override.
    fn execute_with_path(
        &self,
        _program: &str,
        _arguments: &[String],
        _input: &[u8],
        _path: &OsStr,
    ) -> io::Result<ProcessOutput> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Execution with a PATH override is unavailable",
        ))
    }

    /// Reads Git objects in an invocation-owned repository with isolated configuration.
    fn isolated_git(&self, directory: &Path, arguments: &[String]) -> io::Result<ProcessOutput> {
        self.isolated_git_with_input(directory, arguments, &[])
    }

    /// Reads Git objects in an invocation-owned repository while feeding bytes on stdin.
    fn isolated_git_with_input(
        &self,
        directory: &Path,
        arguments: &[String],
        input: &[u8],
    ) -> io::Result<ProcessOutput> {
        let mut explicit = vec!["-C".to_owned(), directory.to_string_lossy().into_owned()];
        explicit.extend_from_slice(arguments);
        self.execute("git", &explicit, input)
    }

    /// Fetches Azure objects with a URL-scoped bearer header outside process arguments.
    fn isolated_git_oauth(
        &self,
        _directory: &Path,
        _arguments: &[String],
        _url: &str,
        _token: &str,
    ) -> io::Result<ProcessOutput> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "OAuth Git execution is unavailable",
        ))
    }
}

/// Captures provider output without depending on the console's encoding.
///
/// Transport decodes these bytes only after inspecting exit success. Keeping
/// stderr separate preserves refusal evidence without mixing it into JSON.
#[derive(Debug)]
#[non_exhaustive]
pub struct ProcessOutput {
    /// Distinguishes a provider refusal from successful stdout evidence.
    pub success: bool,
    /// Native process exit code when the operating system supplied one.
    pub exit_code: Option<i32>,
    /// Provider data or token output, retained as bytes until transport decodes it.
    pub stdout: Vec<u8>,
    /// Failure evidence used for classification, not a successful result stream.
    pub stderr: Vec<u8>,
}

impl ProcessOutput {
    /// Supplies the captured result from a launcher or an injected test process.
    #[must_use]
    pub fn new(success: bool, stdout: Vec<u8>, stderr: Vec<u8>) -> Self {
        Self {
            success,
            exit_code: if success { Some(0) } else { None },
            stdout,
            stderr,
        }
    }

    /// Builds output whose success state follows the native exit code.
    #[must_use]
    pub fn from_exit_code(exit_code: Option<i32>, stdout: Vec<u8>, stderr: Vec<u8>) -> Self {
        Self {
            success: exit_code == Some(0),
            exit_code,
            stdout,
            stderr,
        }
    }
}

/// Launches native programs with an explicit working directory.
///
/// The executable constructs one instance per invocation and passes it to
/// `run`. Provider CLIs retain responsibility for their own authentication stores.
#[derive(Debug)]
pub struct NativeProcess {
    /// Execution context for provider tools, never a source of target coordinates.
    directory: PathBuf,
}

impl NativeProcess {
    /// Binds provider execution to the caller-selected working directory.
    #[must_use]
    pub fn new(directory: &Path) -> Self {
        Self {
            directory: directory.to_owned(),
        }
    }

    /// Drains output concurrently with input so large JSON payloads can complete.
    fn launch(
        &self,
        program: &str,
        arguments: &[String],
        input: &[u8],
        options: LaunchOptions<'_>,
    ) -> io::Result<ProcessOutput> {
        let is_git = is_git_executable(program);
        #[cfg(windows)]
        let program = resolve_program(program, options.path)?;
        // Native Unix lookup skips non-executable PATH entries and preserves exec errors.
        let mut command = Command::new(program);
        if is_git {
            for (key, _) in env::vars_os() {
                let key_upper = key.to_string_lossy().to_ascii_uppercase();
                // -C only changes Git's starting directory. Inherited repository and
                // index selectors can still redirect reads or writes to another checkout.
                let remove = if options.isolated_git {
                    key_upper.starts_with("GIT_")
                } else {
                    matches!(
                        key_upper.as_str(),
                        "GIT_DIR"
                            | "GIT_WORK_TREE"
                            | "GIT_INDEX_FILE"
                            | "GIT_COMMON_DIR"
                            | "GIT_OBJECT_DIRECTORY"
                            | "GIT_ALTERNATE_OBJECT_DIRECTORIES"
                            | "GIT_NAMESPACE"
                            | "GIT_PREFIX"
                            | "GIT_SUPER_PREFIX"
                    )
                };
                if remove {
                    command.env_remove(key);
                }
            }
        }
        if options.isolated_git {
            // Isolated Git callers must not inherit user or system configuration.
            command
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", self.directory.join("empty-config"))
                .env("GIT_CONFIG_SYSTEM", self.directory.join("empty-config"));
        }
        if let Some((url, token)) = options.oauth {
            // The secret stays off argv and disk; the header matches only the trusted repository.
            command
                .env("GIT_CONFIG_COUNT", "1")
                .env("GIT_CONFIG_KEY_0", format!("http.{url}.extraHeader"))
                .env(
                    "GIT_CONFIG_VALUE_0",
                    format!("Authorization: Bearer {token}"),
                );
        }
        if let Some(path) = options.path {
            command.env("PATH", path);
        }
        command
            .args(arguments)
            .current_dir(options.directory)
            .env("GH_PAGER", "")
            .env("GH_PROMPT_DISABLED", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        execute_child(command, input)
    }
}

impl Process for NativeProcess {
    fn execute(
        &self,
        program: &str,
        arguments: &[String],
        input: &[u8],
    ) -> io::Result<ProcessOutput> {
        self.launch(
            program,
            arguments,
            input,
            LaunchOptions {
                isolated_git: false,
                oauth: None,
                directory: &self.directory,
                path: None,
            },
        )
    }

    fn execute_in(
        &self,
        program: &str,
        arguments: &[String],
        input: &[u8],
        directory: &Path,
        path: Option<&OsStr>,
    ) -> io::Result<ProcessOutput> {
        self.launch(
            program,
            arguments,
            input,
            LaunchOptions {
                isolated_git: false,
                oauth: None,
                directory,
                path,
            },
        )
    }

    fn execute_with_path(
        &self,
        program: &str,
        arguments: &[String],
        input: &[u8],
        path: &OsStr,
    ) -> io::Result<ProcessOutput> {
        self.launch(
            program,
            arguments,
            input,
            LaunchOptions {
                isolated_git: false,
                oauth: None,
                directory: &self.directory,
                path: Some(path),
            },
        )
    }

    fn isolated_git_with_input(
        &self,
        directory: &Path,
        arguments: &[String],
        input: &[u8],
    ) -> io::Result<ProcessOutput> {
        Self::new(directory).launch(
            "git",
            arguments,
            input,
            LaunchOptions {
                isolated_git: true,
                oauth: None,
                directory,
                path: None,
            },
        )
    }

    fn isolated_git_oauth(
        &self,
        directory: &Path,
        arguments: &[String],
        url: &str,
        token: &str,
    ) -> io::Result<ProcessOutput> {
        Self::new(directory).launch(
            "git",
            arguments,
            &[],
            LaunchOptions {
                isolated_git: true,
                oauth: Some((url, token)),
                directory,
                path: None,
            },
        )
    }
}

/// Carries child-only execution context through the common launcher.
#[derive(Clone, Copy)]
struct LaunchOptions<'a> {
    isolated_git: bool,
    oauth: Option<(&'a str, &'a str)>,
    directory: &'a Path,
    path: Option<&'a OsStr>,
}

/// Drains both output pipes while feeding input, preserving an early provider refusal.
fn execute_child(mut command: Command, input: &[u8]) -> io::Result<ProcessOutput> {
    let mut child = command.spawn()?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("Child stdin was not piped"))?;
    // wait_with_output drains both output pipes while the writer feeds stdin.
    // Sequential pipe access deadlocks for large provider documents.
    thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.write_all(input));
        let output = child.wait_with_output();
        let written = writer
            .join()
            .map_err(|_panic| io::Error::other("Child input writer panicked"))?;
        let output = output?;
        // A failing provider can close stdin before consuming the complete request.
        // Preserve its refusal response instead of replacing it with BrokenPipe.
        if output.status.success() {
            written?;
        }
        Ok(ProcessOutput::from_exit_code(
            output.status.code(),
            output.stdout,
            output.stderr,
        ))
    })
}

/// Windows PATH discovery includes Azure CLI's command shim.
#[cfg(windows)]
fn resolve_program(program: &str, path_override: Option<&OsStr>) -> io::Result<PathBuf> {
    let path = Path::new(program);
    if path.components().count() > 1 {
        return Ok(path.to_owned());
    }
    // Executable selection must use the same PATH that the child will inherit.
    let search = path_override
        .map(OsStr::to_owned)
        .or_else(|| env::var_os("PATH"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "PATH is not configured"))?;
    for directory in env::split_paths(&search) {
        let extensions = [".exe", ".cmd", ".bat", ""];
        for extension in extensions {
            let candidate = directory.join(format!("{program}{extension}"));
            if candidate.is_file() {
                // Rust's Windows process implementation invokes .cmd/.bat through cmd.exe
                // and escapes each argument; payload JSON remains on stdin.
                return Ok(candidate);
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("{program} was not found on PATH"),
    ))
}

/// Identifies Git invocations regardless of explicit path or Windows `.exe` spelling.
fn is_git_executable(program: &str) -> bool {
    let Some(name) = Path::new(program).file_name().and_then(OsStr::to_str) else {
        return false;
    };
    #[cfg(windows)]
    {
        name.eq_ignore_ascii_case("git") || name.eq_ignore_ascii_case("git.exe")
    }
    #[cfg(not(windows))]
    {
        name == "git"
    }
}

#[cfg(test)]
mod tests {
    use super::{ProcessOutput, is_git_executable};

    #[test]
    fn git_executable_matches_paths_and_platform_spellings() {
        assert!(is_git_executable("git"));
        assert!(is_git_executable("/usr/bin/git"));
        assert!(!is_git_executable("gh"));
        assert!(!is_git_executable("/usr/bin/git-lfs"));
        #[cfg(windows)]
        {
            assert!(is_git_executable("git.exe"));
            assert!(is_git_executable("Git"));
            assert!(is_git_executable(r"C:\Program Files\Git\cmd\git.exe"));
        }
    }

    #[test]
    fn process_output_derives_success_from_exit_code() {
        let success = ProcessOutput::from_exit_code(Some(0), Vec::new(), Vec::new());
        assert!(success.success);
        assert_eq!(success.exit_code, Some(0));
        let failure = ProcessOutput::from_exit_code(Some(7), Vec::new(), Vec::new());
        assert!(!failure.success);
        assert_eq!(failure.exit_code, Some(7));
        let terminated = ProcessOutput::from_exit_code(None, Vec::new(), Vec::new());
        assert!(!terminated.success);
        assert_eq!(terminated.exit_code, None);
    }
}
