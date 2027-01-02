//! master 侧资产库：把 7 个 BOF `.o` 与插件 DLL 映射到逻辑槽位与命令。
//!
//! `.o` 由 `agent/specter/bofs/build-bof.ps1` 生成并保留在该目录；master
//! 编译时把它们嵌进 SmartLink 本体，agent 运行时按 `CommandAsset` 拉取。
//! 这样 agent 产物中不再出现 COFF 指纹，资产更新也不需要改 agent 代码。

use red_cell_common::demon::DemonCommand;

/// 一条可下发的资产（COFF BOF 或插件 DLL）。
#[derive(Debug, Clone, Copy)]
pub(super) struct AssetBlob {
    /// 逻辑槽位名（agent 按它查找）。
    pub(super) name: &'static str,
    /// 资产字节。
    pub(super) bytes: &'static [u8],
}

/// `fs` 槽位：文件系统短回执。
const FS_BYTES: &[u8] = include_bytes!("../../../../agent/specter/bofs/fs/fs.o");
/// `proc` 槽位：进程枚举/管理回执。
const PROC_BYTES: &[u8] = include_bytes!("../../../../agent/specter/bofs/proc/proc.o");
/// `inject` 槽位：Shellcode/DLL 注入。
const INJECT_BYTES: &[u8] = include_bytes!("../../../../agent/specter/bofs/inject/inject.o");
/// `harvest` 槽位：凭据采集。
const HARVEST_BYTES: &[u8] = include_bytes!("../../../../agent/specter/bofs/harvest/harvest.o");
/// `screenshot` 槽位：抓屏。
const SCREENSHOT_BYTES: &[u8] =
    include_bytes!("../../../../agent/specter/bofs/screenshot/screenshot.o");
/// `input` 槽位：键鼠输入（HTTP 队列路径）。
const INPUT_BYTES: &[u8] = include_bytes!("../../../../agent/specter/bofs/input/input.o");
/// `clipboard` 槽位：剪贴板（HTTP 队列路径）。
const CLIPBOARD_BYTES: &[u8] =
    include_bytes!("../../../../agent/specter/bofs/clipboard/clipboard.o");
/// `kerberos` 槽位：Kerberos 插件 DLL（由 `specter-kerberos-plugin` 构建）。
const KERBEROS_PLUGIN_BYTES: &[u8] = include_bytes!("../../../assets/plugins/kerberos.dll");
/// `token` 槽位：token 管理插件 DLL（由 `specter-token-plugin` 构建）。
const TOKEN_PLUGIN_BYTES: &[u8] = include_bytes!("../../../assets/plugins/token.dll");
/// `recon` 槽位：信息收集插件 DLL（由 `specter-net-plugin` 构建，兼容原网络枚举子命令）。
const RECON_PLUGIN_BYTES: &[u8] = include_bytes!("../../../assets/plugins/net.dll");
/// `clip-rt` 槽位：KCP 实时剪贴板插件（由 `specter-clipboard-plugin` 构建）。
///
/// 屏幕流（2590）启动前预下发：实时 2610 通道不再等 HTTP 轮询，插件需要先到 agent。
const CLIP_RT_PLUGIN_BYTES: &[u8] = include_bytes!("../../../assets/plugins/clip-rt.dll");
/// `input-rt` 槽位：KCP 实时键鼠输入插件（由 `specter-input-plugin` 构建）。
///
/// 与 clip-rt 一样在屏幕流启动（2590）前预下发。
const INPUT_RT_PLUGIN_BYTES: &[u8] = include_bytes!("../../../assets/plugins/input-rt.dll");
/// `persist` 槽位：持久化子系统插件（`CommandPersist` + `CommandUninstall`）。
const PERSIST_PLUGIN_BYTES: &[u8] = include_bytes!("../../../assets/plugins/persist.dll");
/// `screen-capture` 槽位：U4 屏幕采集试点插件（由 `specter-screen-capture-plugin` 构建）。
const SCREEN_CAPTURE_PLUGIN_BYTES: &[u8] =
    include_bytes!("../../../assets/plugins/screen-capture.dll");

/// 根据命令号返回该命令需要的资产；无需资产的命令返回 `None`。
pub(super) fn for_command(command_id: u32) -> Option<AssetBlob> {
    let asset = match DemonCommand::try_from(command_id).ok()? {
        DemonCommand::CommandFs => AssetBlob { name: "fs", bytes: FS_BYTES },
        DemonCommand::CommandProc | DemonCommand::CommandProcList => {
            AssetBlob { name: "proc", bytes: PROC_BYTES }
        }
        DemonCommand::CommandInjectShellcode
        | DemonCommand::CommandInjectDll
        | DemonCommand::CommandSpawnDll
        | DemonCommand::CommandProcPpidSpoof => AssetBlob { name: "inject", bytes: INJECT_BYTES },
        DemonCommand::CommandHarvest => AssetBlob { name: "harvest", bytes: HARVEST_BYTES },
        DemonCommand::CommandScreenshot => {
            AssetBlob { name: "screenshot", bytes: SCREENSHOT_BYTES }
        }
        DemonCommand::CommandInput => AssetBlob { name: "input", bytes: INPUT_BYTES },
        DemonCommand::CommandClipboard => AssetBlob { name: "clipboard", bytes: CLIPBOARD_BYTES },
        DemonCommand::CommandKerberos => {
            AssetBlob { name: "kerberos", bytes: KERBEROS_PLUGIN_BYTES }
        }
        DemonCommand::CommandToken => AssetBlob { name: "token", bytes: TOKEN_PLUGIN_BYTES },
        DemonCommand::CommandNet => AssetBlob { name: "recon", bytes: RECON_PLUGIN_BYTES },
        DemonCommand::CommandScreenStream => {
            AssetBlob { name: "clip-rt", bytes: CLIP_RT_PLUGIN_BYTES }
        }
        DemonCommand::CommandPersist | DemonCommand::CommandUninstall => {
            AssetBlob { name: "persist", bytes: PERSIST_PLUGIN_BYTES }
        }
        _ => return None,
    };
    Some(asset)
}

/// 该命令在下发前需要推送到 agent 的全部资产：主资产 + 附加预加载插件。
///
/// 屏幕流启动（2590）除 clip-rt 外还需 `input-rt`（KCP 2600 实时键鼠入口）。
pub(super) fn preload_assets(command_id: u32) -> Vec<AssetBlob> {
    let mut assets = Vec::new();
    if let Some(primary) = for_command(command_id) {
        assets.push(primary);
    }
    if command_id == u32::from(DemonCommand::CommandScreenStream) {
        assets.push(AssetBlob { name: "input-rt", bytes: INPUT_RT_PLUGIN_BYTES });
        assets.push(AssetBlob { name: "screen-capture", bytes: SCREEN_CAPTURE_PLUGIN_BYTES });
    }
    assets
}

#[cfg(test)]
mod tests {
    use super::*;
    use red_cell_common::asset::{MAX_ASSET_BYTES, encode_put, sha256_id};

    fn assert_x64_coff(asset: AssetBlob) {
        assert!(
            asset.bytes.len() > 20 && asset.bytes.len() <= MAX_ASSET_BYTES,
            "asset {} has invalid size",
            asset.name
        );
        let machine = u16::from_le_bytes([asset.bytes[0], asset.bytes[1]]);
        let sections = u16::from_le_bytes([asset.bytes[2], asset.bytes[3]]);
        assert_eq!(machine, 0x8664, "asset {} must be x86-64 COFF", asset.name);
        assert!(sections > 0, "asset {} must have sections", asset.name);
        let payload = encode_put(asset.name, asset.bytes).expect("asset must encode");
        let id_len_offset = 1 + 1 + 2 + asset.name.len();
        assert_eq!(
            &payload[id_len_offset..id_len_offset + 32],
            &sha256_id(asset.bytes),
            "asset id must be sha256 of bytes"
        );
    }

    #[test]
    fn all_seven_assets_are_x64_coff() {
        for name in ["fs", "proc", "inject", "harvest", "screenshot", "input", "clipboard"] {
            let asset = for_command(match name {
                "fs" => u32::from(DemonCommand::CommandFs),
                "proc" => u32::from(DemonCommand::CommandProc),
                "inject" => u32::from(DemonCommand::CommandInjectShellcode),
                "harvest" => u32::from(DemonCommand::CommandHarvest),
                "screenshot" => u32::from(DemonCommand::CommandScreenshot),
                "input" => u32::from(DemonCommand::CommandInput),
                _ => u32::from(DemonCommand::CommandClipboard),
            })
            .unwrap_or_else(|| panic!("missing asset for {name}"));
            assert_eq!(asset.name, name);
            assert_x64_coff(asset);
        }
    }

    #[test]
    fn all_inject_variants_share_inject_asset() {
        for command in [
            DemonCommand::CommandInjectShellcode,
            DemonCommand::CommandInjectDll,
            DemonCommand::CommandSpawnDll,
            DemonCommand::CommandProcPpidSpoof,
        ] {
            assert_eq!(for_command(u32::from(command)).expect("inject asset").name, "inject");
        }
    }

    #[test]
    fn non_bof_commands_need_no_asset() {
        assert!(for_command(u32::from(DemonCommand::CommandAsset)).is_none());
        assert!(for_command(u32::MAX).is_none());
    }

    #[test]
    fn kerberos_command_maps_to_plugin_dll() {
        let asset =
            for_command(u32::from(DemonCommand::CommandKerberos)).expect("kerberos plugin asset");
        assert_eq!(asset.name, "kerberos");
        assert_eq!(&asset.bytes[..2], b"MZ");
        assert!(asset.bytes.windows(21).any(|window| window == b"specter_plugin_handle"));
        assert!(asset.bytes.len() <= MAX_ASSET_BYTES);
        let payload = encode_put(asset.name, asset.bytes).expect("plugin encodes");
        let id_len_offset = 1 + 1 + 2 + asset.name.len();
        assert_eq!(
            &payload[id_len_offset..id_len_offset + 32],
            &sha256_id(asset.bytes),
            "plugin id must be sha256 of bytes"
        );
    }

    #[test]
    fn token_command_maps_to_plugin_dll() {
        let asset = for_command(u32::from(DemonCommand::CommandToken)).expect("token plugin asset");
        assert_eq!(asset.name, "token");
        assert_eq!(&asset.bytes[..2], b"MZ");
        assert!(asset.bytes.windows(21).any(|window| window == b"specter_plugin_handle"));
        assert!(asset.bytes.len() <= MAX_ASSET_BYTES);
    }

    #[test]
    fn net_command_maps_to_plugin_dll() {
        let asset = for_command(u32::from(DemonCommand::CommandNet)).expect("net plugin asset");
        assert_eq!(asset.name, "recon");
        assert_eq!(&asset.bytes[..2], b"MZ");
        assert!(asset.bytes.windows(21).any(|window| window == b"specter_plugin_handle"));
        assert!(asset.bytes.len() <= MAX_ASSET_BYTES);
    }

    /// 屏幕流启动（2590）前预下发实时剪贴板插件，供后续 KCP 2610 通道使用。
    #[test]
    fn screen_stream_command_maps_to_realtime_clipboard_plugin() {
        let asset = for_command(u32::from(DemonCommand::CommandScreenStream))
            .expect("screen stream plugin asset");
        assert_eq!(asset.name, "clip-rt");
        assert_eq!(&asset.bytes[..2], b"MZ");
        assert!(asset.bytes.windows(23).any(|window| window == b"specter_plugin_realtime"));
        assert!(asset.bytes.len() <= MAX_ASSET_BYTES);
    }

    /// 屏幕流启动前还必须预下发 input-rt（KCP 2600 实时输入插件）。
    #[test]
    fn screen_stream_preloads_realtime_input_plugin() {
        let assets = preload_assets(u32::from(DemonCommand::CommandScreenStream));
        let names: Vec<&str> = assets.iter().map(|asset| asset.name).collect();
        assert_eq!(names, vec!["clip-rt", "input-rt", "screen-capture"]);
        let input = assets[1];
        assert_eq!(&input.bytes[..2], b"MZ");
        assert!(input.bytes.windows(23).any(|window| window == b"specter_plugin_realtime"));
        assert!(input.bytes.len() <= MAX_ASSET_BYTES);
        let capture = assets[2];
        assert_eq!(capture.name, "screen-capture");
        assert_eq!(&capture.bytes[..2], b"MZ");
        assert!(capture.bytes.windows(21).any(|window| window == b"specter_plugin_handle"));
        assert!(capture.bytes.len() <= MAX_ASSET_BYTES);
        // 其它命令没有额外预加载。
        assert!(preload_assets(u32::from(DemonCommand::CommandAsset)).is_empty());
    }

    /// 持久化与卸载命令都映射到 persist 插件 DLL。
    #[test]
    fn persist_commands_map_to_plugin_dll() {
        for command in [DemonCommand::CommandPersist, DemonCommand::CommandUninstall] {
            let asset = for_command(u32::from(command)).expect("persist plugin asset");
            assert_eq!(asset.name, "persist");
            assert_eq!(&asset.bytes[..2], b"MZ");
            assert!(asset.bytes.windows(21).any(|window| window == b"specter_plugin_handle"));
            assert!(asset.bytes.len() <= MAX_ASSET_BYTES);
        }
    }
}
