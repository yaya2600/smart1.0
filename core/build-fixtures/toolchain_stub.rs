use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

/// A sidecar file next to this executable, `<exe>.env`, one `KEY=VALUE` per line.
fn sidecar() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    let mut p = exe.into_os_string();
    p.push(".env");
    Some(PathBuf::from(p))
}

fn load_sidecar() {
    let Some(path) = sidecar() else { return };
    let Ok(content) = fs::read_to_string(&path) else { return };
    for line in content.lines() {
        if let Some((k, v)) = line.split_once('=') {
            // The sidecar is line-based, so multi-line stderr/stdout values are
            // stored with escaped newlines (written by support::sidecar_lines);
            // expand them here. Other keys may contain real backslashes (Windows
            // paths), so they are copied verbatim.
            let value = if k == "STUB_STDERR" || k == "STUB_STDOUT" {
                v.replace("\\n", "\n")
            } else {
                v.to_owned()
            };
            env::set_var(k, value);
        }
    }
}

fn find_output_target(args: &[OsString]) -> Option<PathBuf> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "-o" {
            return iter.next().map(PathBuf::from);
        }
    }
    None
}

fn main() -> ExitCode {
    load_sidecar();
    let args: Vec<OsString> = env::args_os().skip(1).collect();

    if let Some(record) = env::var_os("STUB_ARGS_FILE") {
        let mut line = String::new();
        for arg in &args {
            line.push_str(&arg.to_string_lossy());
            line.push('\n');
        }
        if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(&record) {
            let _ = file.write_all(line.as_bytes());
        }
    }

    if let Some(content) = env::var_os("STUB_OUTPUT_CONTENT") {
        if let Some(target) = find_output_target(&args) {
            if let Some(parent) = target.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(&target, content.as_encoded_bytes());
        }
    }

    if let Some(dest) = env::var_os("STUB_TEMPLATE_COPY") {
        let source = PathBuf::from("MainStager.c");
        if source.is_file() {
            let _ = fs::copy(&source, &dest);
        }
    }

    if let Some(stdout) = env::var_os("STUB_STDOUT") {
        if !stdout.is_empty() {
            let mut h = std::io::stdout();
            let _ = h.write_all(stdout.as_encoded_bytes());
            let _ = h.write_all(b"\n");
            let _ = h.flush();
        }
    }

    if let Some(stderr) = env::var_os("STUB_STDERR") {
        if !stderr.is_empty() {
            let mut h = std::io::stderr();
            let _ = h.write_all(stderr.as_encoded_bytes());
            let _ = h.write_all(b"\n");
            let _ = h.flush();
        }
    }

    let code = env::var("STUB_EXIT").ok().and_then(|v| v.parse::<u8>().ok()).unwrap_or(0);
    ExitCode::from(code)
}
