//! Demon block from the YAOTL profile (agent defaults, HKDF secrets, injection).

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Job execution mode for Archon post-exploitation commands (ARC-09).
///
/// - `Thread` (default): spawns a new OS thread per job (Demon-compatible).
/// - `Threadpool`: queues each job onto the NT thread pool, suppressing new
///   thread creation to defeat thread-count anomaly detectors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobExecutionMode {
    #[default]
    Thread,
    Threadpool,
}

/// Demon build-time defaults and injection settings.
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct DemonConfig {
    /// Beacon sleep interval.
    #[serde(rename = "Sleep", default)]
    pub sleep: Option<u64>,
    /// Beacon jitter percentage.
    #[serde(rename = "Jitter", default)]
    pub jitter: Option<u8>,
    /// Enable indirect syscall dispatch.
    #[serde(rename = "IndirectSyscall", default)]
    pub indirect_syscall: bool,
    /// Enable stack duplication.
    #[serde(rename = "StackDuplication", default)]
    pub stack_duplication: bool,
    /// Sleep obfuscation technique name.
    #[serde(rename = "SleepTechnique", default)]
    pub sleep_technique: Option<String>,
    /// Proxy loading mode.
    #[serde(rename = "ProxyLoading", default)]
    pub proxy_loading: Option<String>,
    /// AMSI/ETW patching mode.
    /// Accepts canonical ARC-01 values: "patch" | "hwbp" | "none".
    /// Legacy GUI values "Memory" and "Hardware breakpoints" are also accepted.
    /// Profile key: `AmsiEtw` (ARC-01 canonical) or `AmsiEtwPatching` (legacy).
    #[serde(rename = "AmsiEtwPatching", alias = "AmsiEtw", default)]
    pub amsi_etw_patching: Option<String>,
    /// Process injection defaults.
    #[serde(rename = "Injection", default)]
    pub injection: Option<ProcessInjectionConfig>,
    /// Named pipe used for .NET output transport.
    #[serde(rename = "DotNetNamePipe", default)]
    pub dotnet_name_pipe: Option<String>,
    /// PE/loader binary customization.
    #[serde(rename = "Binary", default)]
    pub binary: Option<BinaryConfig>,
    /// Whether to trust `X-Forwarded-For`.
    #[serde(rename = "TrustXForwardedFor", default)]
    pub trust_x_forwarded_for: bool,
    /// Explicit redirector peers or networks allowed to supply forwarded client IP headers.
    #[serde(
        rename = "TrustedProxyPeers",
        default,
        deserialize_with = "crate::config::serde_helpers::deserialize_one_or_many"
    )]
    pub trusted_proxy_peers: Vec<String>,
    /// Enable heap encryption during sleep (ARC-04).
    ///
    /// When `true` (the default), the Archon agent encrypts all agent-owned
    /// heap allocations before entering the sleep obfuscation routine and
    /// decrypts them on wake.  This prevents memory scanners from finding
    /// cleartext strings or structures while the agent is idle.
    ///
    /// HCL profile key: `HeapEnc` (boolean, default `true`).
    #[serde(rename = "HeapEnc", default = "crate::config::serde_helpers::default_true")]
    pub heap_enc: bool,
    /// Job execution mode for post-exploitation commands (ARC-09).
    ///
    /// HCL profile key: `JobExecution` (accepted values: `"thread"`, `"threadpool"`).
    #[serde(rename = "JobExecution", default)]
    pub job_execution: JobExecutionMode,
    /// Optional victim DLL name for module-stomping injection (ARC-05).
    ///
    /// When set (e.g. `"WINMM.DLL"`), Archon searches the PEB
    /// `InLoadOrderModuleList` for this module (case-insensitive) and stomps it
    /// instead of auto-selecting.  When absent, Archon picks the first suitable
    /// already-mapped module automatically.
    ///
    /// HCL profile key: `StompDll` (string, default: auto-select).
    #[serde(rename = "StompDll", default)]
    pub stomp_dll: Option<String>,
}

impl Default for DemonConfig {
    /// 内置默认值，与旧 YAOTL 缺省行为保持一致。
    ///
    /// 注意 `heap_enc` 在 serde 层是 `default = true`，手写 Default 必须显式给 `true`，
    /// 否则默认配置与反序列化缺省值会不一致。
    fn default() -> Self {
        Self {
            sleep: Some(2),
            jitter: Some(15),
            indirect_syscall: false,
            stack_duplication: false,
            sleep_technique: None,
            proxy_loading: None,
            amsi_etw_patching: Some("hwbp".to_owned()),
            injection: None,
            dotnet_name_pipe: None,
            binary: None,
            trust_x_forwarded_for: false,
            trusted_proxy_peers: Vec::new(),
            heap_enc: true,
            job_execution: JobExecutionMode::Thread,
            stomp_dll: None,
        }
    }
}

impl fmt::Debug for DemonConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DemonConfig")
            .field("sleep", &self.sleep)
            .field("jitter", &self.jitter)
            .field("indirect_syscall", &self.indirect_syscall)
            .field("stack_duplication", &self.stack_duplication)
            .field("sleep_technique", &self.sleep_technique)
            .field("proxy_loading", &self.proxy_loading)
            .field("amsi_etw_patching", &self.amsi_etw_patching)
            .field("injection", &self.injection)
            .field("dotnet_name_pipe", &self.dotnet_name_pipe)
            .field("binary", &self.binary)
            .field("trust_x_forwarded_for", &self.trust_x_forwarded_for)
            .field("trusted_proxy_peers", &self.trusted_proxy_peers)
            .field("heap_enc", &self.heap_enc)
            .field("job_execution", &self.job_execution)
            .field("stomp_dll", &self.stomp_dll)
            .finish()
    }
}

/// Spawn-to process defaults for injection.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ProcessInjectionConfig {
    /// 64-bit spawn-to path.
    #[serde(rename = "Spawn64", default)]
    pub spawn64: Option<String>,
    /// 32-bit spawn-to path.
    #[serde(rename = "Spawn32", default)]
    pub spawn32: Option<String>,
}

/// Binary patching options for generated payloads.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct BinaryConfig {
    /// PE header overrides.
    #[serde(rename = "Header", default)]
    pub header: Option<HeaderConfig>,
    /// Replacement strings for x64 builds.
    #[serde(rename = "ReplaceStrings-x64", default)]
    pub replace_strings_x64: BTreeMap<String, String>,
    /// Replacement strings for x86 builds.
    #[serde(rename = "ReplaceStrings-x86", default)]
    pub replace_strings_x86: BTreeMap<String, String>,
}

/// PE header customization options.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct HeaderConfig {
    /// DOS header magic for x64 payloads.
    #[serde(rename = "MagicMz-x64", default)]
    pub magic_mz_x64: Option<String>,
    /// DOS header magic for x86 payloads.
    #[serde(rename = "MagicMz-x86", default)]
    pub magic_mz_x86: Option<String>,
    /// Forced compile timestamp.
    #[serde(rename = "CompileTime", default)]
    pub compile_time: Option<String>,
    /// Image size override for x64 payloads.
    #[serde(rename = "ImageSize-x64", default)]
    pub image_size_x64: Option<u32>,
    /// Image size override for x86 payloads.
    #[serde(rename = "ImageSize-x86", default)]
    pub image_size_x86: Option<u32>,
}
