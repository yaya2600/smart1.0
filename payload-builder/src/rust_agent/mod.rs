//! Rust-based agent build pipeline (Phantom, Specter).
//!
//! Extracted from `payload_builder/mod.rs` to keep the module focused on the
//! Archon C/ASM build pipeline while isolating the `cargo build`-based flow for
//! Rust agents.

use std::path::Path;
use std::process::Stdio;

use sha2::{Digest, Sha256};
use tokio::process::Command;

use red_cell_common::ListenerConfig;
use red_cell_common::config::DemonConfig;
use red_cell_common::operator::CompilerDiagnostic;

use super::cache::{CacheKey, source_fingerprint};
use super::{
    BuildProgress, MAX_STDERR_TAIL_LINES, PayloadArtifact, PayloadBuildError,
    PayloadBuilderService, append_manifest, build_manifest, cargo_zigbuild_available,
    phantom_build_supported_on_current_host, workspace_root, zig_executable_path,
};

mod env;
mod script;
pub(crate) mod url;

use env::{
    clear_inherited_rust_agent_bake_env, pinned_cert_pem_for_rust_listener, rust_agent_env_vars,
};

pub use script::{build_script_filename, render_phantom_build_script};

/// 为 Rust Agent 构建生成完整环境变量集合（含 TLS 证书读取）。
///
/// 对外只暴露这一个入口：证书路径的异步读取与纯函数式的环境变量拼装
/// 必须成对调用，否则调用方容易漏掉证书，导致产物缺少证书固定。
pub async fn rust_agent_build_env(
    listener: &ListenerConfig,
    env_prefix: &str,
    demon: &DemonConfig,
    listener_pub_key: Option<[u8; 32]>,
) -> Result<Vec<(String, String)>, PayloadBuildError> {
    let pinned_cert_pem = pinned_cert_pem_for_rust_listener(listener).await?;
    rust_agent_env_vars(listener, env_prefix, demon, listener_pub_key, pinned_cert_pem)
}

impl PayloadBuilderService {
    /// Compile a Rust-based agent (Phantom / Specter) via `cargo build --release`.
    ///
    /// The listener configuration is passed to the agent binary via environment
    /// variables so it can be embedded at compile time (`option_env!`) or read
    /// at runtime.  The resulting release binary is read from the cargo target
    /// directory and returned as the payload artifact.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn build_rust_agent<F>(
        &self,
        listener: &ListenerConfig,
        agent_name: &str,
        source_root: &Path,
        target_triple: &str,
        file_extension: &'static str,
        listener_pub_key: Option<[u8; 32]>,
        demon: &DemonConfig,
        progress: &mut F,
    ) -> Result<PayloadArtifact, PayloadBuildError>
    where
        F: FnMut(BuildProgress),
    {
        if !source_root.exists() {
            return Err(PayloadBuildError::ToolchainUnavailable {
                message: format!(
                    "{} source tree not found at {}",
                    agent_name,
                    source_root.display()
                ),
            });
        }

        // Phantom 的产物固定是 x86_64 Linux ELF：Linux 主机直接用系统 cargo
        // 编译，Windows / macOS 主机则靠 zig 交叉链接（cargo-zigbuild）。
        // 找不到 zig 时提前给出可操作的提示，而不是让 cargo 抛出一串与
        // 真实原因无关的依赖编译错误。
        // 非 Linux 主机上 Phantom 走 `cargo zigbuild`：由 zig 提供 glibc
        // 交叉链接（默认 glibc 2.17 下限）。这里必须用动态链接目标而不是
        // musl 静态目标，否则 Phantom 的 x11-dl 无法 dlopen libX11/libXtst，
        // 截图与屏幕控制都会失效。
        let cross_link_via_zig = agent_name == "phantom" && !cfg!(target_os = "linux");

        if cross_link_via_zig && !phantom_build_supported_on_current_host() {
            return Err(PayloadBuildError::ToolchainUnavailable {
                message: "Phantom 交叉编译需要 zig：请执行 pip install ziglang，再把 zig 加入 PATH 或设置 ZIG 环境变量；设置完成后直接重试即可，不需要重启本程序".to_owned(),
            });
        }

        // zig 就绪但 cargo-zigbuild 没装时，cargo 只会报 "no such command:
        // zigbuild"，离真正原因（缺子命令）太远。这里提前拦下，直接说明要装哪个。
        if cross_link_via_zig && !cargo_zigbuild_available() {
            return Err(PayloadBuildError::ToolchainUnavailable {
                message: "Phantom 交叉编译需要 cargo-zigbuild 子命令：请执行 cargo install cargo-zigbuild 后重试".to_owned(),
            });
        }

        // Derive the environment variable prefix from the agent name
        // (e.g. "phantom" → "PHANTOM", "specter" → "SPECTER").
        let env_prefix = agent_name.to_ascii_uppercase();

        // The TLS cert PEM is the only env-var input that requires async I/O.
        // Read it here so rust_agent_env_vars() stays pure/sync and trivially
        // unit-testable. A configured PEM path must be readable — otherwise the
        // build fails instead of succeeding with pinning silently omitted.
        let pinned_cert_pem = pinned_cert_pem_for_rust_listener(listener).await?;

        let env_vars =
            rust_agent_env_vars(listener, &env_prefix, demon, listener_pub_key, pinned_cert_pem)?;

        // Compute a cache key covering the agent type, target, listener config,
        // agent source tree, and teamserver version.  The source fingerprint is
        // what makes "edit agent code, rebuild" produce a new artifact instead
        // of silently returning the previous binary.
        let cache_input =
            env_vars.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("\n");
        let source_fp = source_fingerprint(source_root)?;
        tracing::debug!(
            agent = agent_name,
            fingerprint = %source_fp,
            "computed rust agent cache source fingerprint"
        );
        let cache_key = CacheKey {
            hex: rust_agent_cache_key(agent_name, target_triple, &cache_input, &source_fp),
            ext: file_extension,
        };

        if let Some(cached) = self.inner.cache.get(&cache_key).await {
            progress(BuildProgress {
                level: "Info".to_owned(),
                message: "cache hit — returning cached artifact".to_owned(),
            });
            return Ok(PayloadArtifact {
                bytes: cached,
                file_name: format!("{agent_name}{file_extension}"),
                format: format!("{agent_name} release"),
                export_name: None,
            });
        }

        progress(BuildProgress {
            level: "Info".to_owned(),
            message: format!("building {agent_name} ({target_triple})"),
        });

        let mut cmd = Command::new("cargo");
        cmd.arg(if cross_link_via_zig { "zigbuild" } else { "build" })
            .arg("--release")
            .arg("--target")
            .arg(target_triple)
            .current_dir(source_root)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        // cargo-zigbuild 需要在自己的 PATH 里找到 zig。子进程不一定继承到用户
        // 手工加到 shell 的目录，因此这里显式把 zig 所在目录前置。
        if cross_link_via_zig
            && let Some(zig_binary) = zig_executable_path()
            && let Some(zig_directory) = zig_binary.parent()
        {
            let mut search_paths = vec![zig_directory.to_path_buf()];
            if let Some(existing) = std::env::var_os("PATH") {
                search_paths.extend(std::env::split_paths(&existing));
            }
            match std::env::join_paths(search_paths) {
                Ok(joined) => {
                    cmd.env("PATH", joined);
                }
                Err(err) => {
                    progress(BuildProgress {
                        level: "Warning".to_owned(),
                        message: format!("failed to prepend zig directory to PATH: {err}"),
                    });
                }
            }
        }

        // `option_env!` / `parse_compile_env` in Phantom/Specter read rustc's
        // environment.  Cargo forwards the parent process env; any stray
        // `PHANTOM_*` / `SPECTER_*` in the teamserver's environment (or a stale
        // shell export) would be baked in even when this build path omits
        // that key from `env_vars` — e.g. wrong kill date or sleep from a
        // previous operator session.  Clear known bake keys, then set exactly
        // what this listener/demon build requires.
        clear_inherited_rust_agent_bake_env(&mut cmd, &env_prefix);

        for (key, value) in &env_vars {
            cmd.env(key, value);
        }

        // Windows GNU 目标需要 MinGW 的 gcc/ar/dlltool 参与 C 依赖编译与链接。
        // 团队服务由计划任务或服务宿主启动时，PATH 往往不含 profile 中配置的
        // 工具链目录；这里显式把 Compiler64 所在目录前置到子进程 PATH，
        // 否则会出现 “failed to find tool gcc.exe” 这类与 agent 代码无关的失败。
        if target_triple.contains("windows-gnu")
            && let Some(bin_dir) = self.inner.toolchain.compiler_x64.parent()
        {
            let mut search_paths = vec![bin_dir.to_path_buf()];
            if let Some(existing) = std::env::var_os("PATH") {
                search_paths.extend(std::env::split_paths(&existing));
            }
            match std::env::join_paths(search_paths) {
                Ok(joined) => {
                    cmd.env("PATH", joined);
                }
                Err(err) => {
                    progress(BuildProgress {
                        level: "Warning".to_owned(),
                        message: format!(
                            "failed to prepend MinGW toolchain directory to PATH: {err}"
                        ),
                    });
                }
            }
        }

        let child = cmd.spawn().map_err(|err| PayloadBuildError::ToolchainUnavailable {
            message: format!("failed to spawn cargo build for {agent_name}: {err}"),
        })?;

        let output = child.wait_with_output().await?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let diagnostics: Vec<CompilerDiagnostic> = stderr
                .lines()
                .filter_map(|line| {
                    if line.contains("error") || line.contains("warning") {
                        Some(CompilerDiagnostic {
                            severity: if line.contains("error") {
                                "error".to_owned()
                            } else {
                                "warning".to_owned()
                            },
                            filename: String::new(),
                            line: 0,
                            column: None,
                            error_code: None,
                            message: line.to_owned(),
                        })
                    } else {
                        None
                    }
                })
                .collect();

            for diag in &diagnostics {
                progress(BuildProgress {
                    level: "Error".to_owned(),
                    message: diag.message.clone(),
                });
            }

            // Cargo 的致命错误固定在输出末尾；只保留开头会把真正的
            // “failed to find tool gcc.exe” 等关键行截掉（历史上因此误报成
            // 无关的 file-lock 提示）。这里改为保留最后 MAX_STDERR_TAIL_LINES 行。
            let all_stderr: Vec<String> =
                stderr.lines().filter(|line| !line.trim().is_empty()).map(str::to_owned).collect();
            let stderr_tail = if all_stderr.len() > MAX_STDERR_TAIL_LINES {
                all_stderr[all_stderr.len() - MAX_STDERR_TAIL_LINES..].to_vec()
            } else {
                all_stderr
            };

            return Err(PayloadBuildError::CommandFailed {
                command: format!(
                    "cargo {} --release --target {target_triple}",
                    if cross_link_via_zig { "zigbuild" } else { "build" }
                ),
                diagnostics,
                stderr_tail,
            });
        }

        // The binary is produced at <workspace_root>/target/<triple>/release/<name>[.exe]
        let binary_name = if file_extension.is_empty() {
            agent_name.to_owned()
        } else {
            format!("{agent_name}{file_extension}")
        };
        let ws_root = workspace_root()?;
        // cargo-zigbuild 的 glibc 后缀（如 `.2.17`）只作用于链接参数，
        // 产物仍落在去掉后缀的 target 目录；直接拼 target_triple 会读不到文件。
        let artifact_triple = super::cargo_artifact_triple(target_triple);
        let artifact_path =
            ws_root.join("target").join(artifact_triple).join("release").join(&binary_name);

        let mut bytes = tokio::fs::read(&artifact_path).await.map_err(|err| {
            PayloadBuildError::Io(std::io::Error::new(
                err.kind(),
                format!(
                    "failed to read compiled {} artifact at {}: {err}",
                    agent_name,
                    artifact_path.display()
                ),
            ))
        })?;

        progress(BuildProgress {
            level: "Info".to_owned(),
            message: format!("{agent_name} binary [{} bytes]", bytes.len()),
        });

        let agent_type_pascal = to_pascal(agent_name);
        let format_label = if file_extension == ".exe" {
            "exe"
        } else if file_extension.is_empty() {
            "elf"
        } else {
            file_extension.trim_start_matches('.')
        };
        let manifest =
            build_manifest(listener, &agent_type_pascal, "x64", format_label, demon, None);
        append_manifest(&mut bytes, &manifest)?;

        progress(BuildProgress {
            level: "Good".to_owned(),
            message: "payload generated".to_owned(),
        });

        self.inner.cache.put(&cache_key, &bytes).await;

        Ok(PayloadArtifact {
            bytes,
            file_name: binary_name,
            format: format!("{agent_name} release"),
            export_name: None,
        })
    }
}

fn to_pascal(name: &str) -> String {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) => c.to_ascii_uppercase().to_string() + chars.as_str(),
        None => String::new(),
    }
}

/// 计算 Rust agent 的载荷缓存键（十六进制 SHA-256）。
///
/// 输入包含 teamserver 版本、agent 名、目标三元组、编译期环境变量与 agent
/// 源码树指纹。任何一项变化都必须得到不同的键：尤其是源码改动而不改版本号
/// 的情况，否则会命中旧产物。
fn rust_agent_cache_key(
    agent_name: &str,
    target_triple: &str,
    cache_input: &str,
    source_fingerprint: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(env!("CARGO_PKG_VERSION").as_bytes());
    hasher.update(b"\0");
    hasher.update(agent_name.as_bytes());
    hasher.update(b"\0");
    hasher.update(target_triple.as_bytes());
    hasher.update(b"\0");
    hasher.update(source_fingerprint.as_bytes());
    hasher.update(b"\0");
    hasher.update(cache_input.as_bytes());
    format!("{:x}", hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::{rust_agent_cache_key, to_pascal};

    #[test]
    fn pascal_case_known_agents() {
        assert_eq!(to_pascal("phantom"), "Phantom");
        assert_eq!(to_pascal("specter"), "Specter");
        assert_eq!(to_pascal("archon"), "Archon");
    }

    #[test]
    fn pascal_case_empty_string() {
        assert_eq!(to_pascal(""), "");
    }

    #[test]
    fn pascal_case_single_char() {
        assert_eq!(to_pascal("a"), "A");
    }

    #[test]
    fn pascal_case_multibyte_first_char() {
        assert_eq!(to_pascal("\u{00e9}agent"), "\u{00e9}agent");
    }

    #[test]
    fn cache_key_changes_when_source_fingerprint_changes() {
        let a = rust_agent_cache_key("specter", "x86_64-pc-windows-gnu", "K=V", "fp-a");
        let b = rust_agent_cache_key("specter", "x86_64-pc-windows-gnu", "K=V", "fp-b");
        assert_ne!(a, b, "源码指纹变化后缓存键必须变化");
    }

    #[test]
    fn cache_key_stable_for_identical_inputs() {
        let a = rust_agent_cache_key("specter", "x86_64-pc-windows-gnu", "K=V", "fp");
        let b = rust_agent_cache_key("specter", "x86_64-pc-windows-gnu", "K=V", "fp");
        assert_eq!(a, b, "相同输入必须得到稳定的缓存键");
    }

    #[test]
    fn cache_key_differs_by_target_and_env() {
        let base = rust_agent_cache_key("phantom", "x86_64-unknown-linux-gnu", "K=V", "fp");
        let other_target =
            rust_agent_cache_key("phantom", "aarch64-unknown-linux-gnu", "K=V", "fp");
        let other_env = rust_agent_cache_key("phantom", "x86_64-unknown-linux-gnu", "K=W", "fp");
        assert_ne!(base, other_target);
        assert_ne!(base, other_env);
    }
}
