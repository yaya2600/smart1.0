//! Cross-platform fake toolchain executables.
//!
//! The payload_builder build tests used to stand up `nasm` and `gcc` with
//! `#!/bin/sh` scripts. That works on POSIX hosts only: on Windows
//! `CreateProcess` cannot start a shell script (nor an extension-less file that
//! happens to contain one), so every stub failed with `os error 193` and the
//! real compile pipeline was never exercised there.
//!
//! These helpers copy a native stub binary — compiled once by
//! `teamserver/build.rs` into `PAYLOAD_BUILDER_STUB` — to whatever path a test
//! wants, and write a sidecar file (`<path>.env`) next to it that tells the
//! stub what to do. The stub reads its own sidecar on start-up, so:
//!
//! * no shell is involved, which makes the behaviour identical on every host;
//! * several stubs can coexist in one test with different behaviours, because
//!   each one reads only the sidecar beside itself;
//! * the production code is untouched — it still just spawns the path it was
//!   given, and the child process inherits nothing but its own sidecar.
//!
//! [`StubBehaviour`] deliberately mirrors the four scripts the suite used to
//! write inline:
//!
//! | Old script | Replacement |
//! |---|---|
//! | nasm writes `asm` to the `-o` target, echoes `nasm-ok` | [`StubBehaviour::nasm_ok`] |
//! | nasm / gcc exits 1 with a message | [`StubBehaviour::failing`] |
//! | gcc appends all argv to a file, writes to `-o` | [`StubBehaviour::args_capture`] |
//! | gcc copies `MainStager.c` aside, writes to `-o` | [`StubBehaviour::template_capture`] |

use std::path::{Path, PathBuf};

/// Behaviour of a fake toolchain executable.
///
/// Each variant maps to the variables understood by the stub binary
/// (`build-fixtures/toolchain_stub.rs`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum StubBehaviour {
    /// Write `asm` into the `-o` target and print `nasm-ok` on stdout.
    ///
    /// Replaces the NASM stub that made the assembler step of a build succeed.
    NasOk,
    /// Write `payload` into the `-o` target.
    ///
    /// Replaces the generic GCC stub that made the compile step succeed.
    GccOk,
    /// Exit non-zero, emitting `stderr` lines first.
    Failing {
        /// Text written to stderr before exiting.
        stderr: String,
    },
    /// Append every argv entry to `args_file`, write `content` to the `-o`
    /// target, and print `stdout_line` on stdout.
    ArgsCapture {
        /// File that receives one argv entry per line.
        args_file: PathBuf,
        /// Bytes written to the `-o` target.
        content: String,
        /// Line printed on stdout after the arguments are recorded.
        stdout_line: Option<String>,
    },
    /// Copy `MainStager.c` from the working directory to `copy_to`, then write
    /// `content` to the `-o` target.
    TemplateCapture {
        /// Destination of the `MainStager.c` copy.
        copy_to: PathBuf,
        /// Bytes written to the `-o` target.
        content: String,
    },
}

impl StubBehaviour {
    /// NASM stub that writes `asm` and echoes `nasm-ok`.
    pub(super) fn nasm_ok() -> Self {
        StubBehaviour::ArgsCapture {
            args_file: PathBuf::new(),
            content: "asm".to_owned(),
            stdout_line: Some("nasm-ok".to_owned()),
        }
    }

    /// GCC stub that writes `payload` into the `-o` target.
    pub(super) fn gcc_ok() -> Self {
        StubBehaviour::GccOk
    }

    /// Compiler stub that fails with the given stderr text.
    pub(super) fn failing(stderr: impl Into<String>) -> Self {
        StubBehaviour::Failing { stderr: stderr.into() }
    }

    /// GCC stub that records argv in `args_file` and writes `content`.
    pub(super) fn args_capture(args_file: &Path, content: impl Into<String>) -> Self {
        StubBehaviour::ArgsCapture {
            args_file: args_file.to_path_buf(),
            content: content.into(),
            stdout_line: None,
        }
    }

    /// GCC stub that additionally copies `MainStager.c` to `copy_to`.
    pub(super) fn template_capture(copy_to: &Path, content: impl Into<String>) -> Self {
        StubBehaviour::TemplateCapture { copy_to: copy_to.to_path_buf(), content: content.into() }
    }

    /// Print `line` on stdout after the arguments are recorded.
    pub(super) fn with_stdout(mut self, line: &str) -> Self {
        if let StubBehaviour::ArgsCapture { stdout_line, .. } = &mut self {
            *stdout_line = Some(line.to_owned());
        }
        self
    }

    /// The sidecar lines that make the stub binary behave this way.
    fn sidecar_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        match self {
            StubBehaviour::NasOk => {
                lines.push("STUB_OUTPUT_CONTENT=asm".to_owned());
                lines.push("STUB_STDOUT=nasm-ok".to_owned());
            }
            StubBehaviour::GccOk => {
                lines.push("STUB_OUTPUT_CONTENT=payload".to_owned());
            }
            StubBehaviour::Failing { stderr } => {
                lines.push("STUB_EXIT=1".to_owned());
                if !stderr.is_empty() {
                    lines.push(format!("STUB_STDERR={}", stderr.replace('\n', "\\n")));
                }
            }
            StubBehaviour::ArgsCapture { args_file, content, stdout_line } => {
                lines.push(format!("STUB_OUTPUT_CONTENT={content}"));
                if !args_file.as_os_str().is_empty() {
                    lines.push(format!("STUB_ARGS_FILE={}", args_file.display()));
                }
                if let Some(line) = stdout_line {
                    lines.push(format!("STUB_STDOUT={}", line.replace('\n', "\\n")));
                }
            }
            StubBehaviour::TemplateCapture { copy_to, content } => {
                lines.push(format!("STUB_OUTPUT_CONTENT={content}"));
                lines.push(format!("STUB_TEMPLATE_COPY={}", copy_to.display()));
            }
        }
        lines
    }
}

/// The stub binary compiled by `teamserver/build.rs`.
const STUB_BIN: &str = env!("PAYLOAD_BUILDER_STUB");

/// Windows will not `CreateProcess` a file without a recognised extension, so
/// every stub path must end in `.exe`.
const STUB_SUFFIX: &str = ".exe";

/// Install a stub at `path` (adding `.exe` when missing) and return the path
/// the production code should spawn.
///
/// The behaviour is stored in a sidecar file next to the executable, which the
/// stub reads on start-up; nothing has to be exported into the test process.
pub(super) fn install_stub(path: &Path, behaviour: StubBehaviour) -> PathBuf {
    let target = with_stub_suffix(path);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).expect("stub parent directory must be creatable");
    }
    std::fs::copy(STUB_BIN, &target).expect("stub binary must be copyable");

    let sidecar = sidecar_path(&target);
    let mut content = behaviour.sidecar_lines().join("\n");
    content.push('\n');
    std::fs::write(&sidecar, content).expect("stub sidecar must be writable");

    target
}

/// The sidecar file that configures the stub installed at `path`.
fn sidecar_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".env");
    PathBuf::from(name)
}

/// Ensure a stub path carries an extension Windows will execute.
fn with_stub_suffix(path: &Path) -> PathBuf {
    if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe")) {
        return path.to_path_buf();
    }
    let mut name = path.as_os_str().to_os_string();
    name.push(STUB_SUFFIX);
    PathBuf::from(name)
}
