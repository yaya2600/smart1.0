use red_cell_common::demon::DemonCommand;

use super::{
    AgentRegistry, CommandDispatcher, DownloadTracker, EventBus, SocketRelayManager, assembly,
    clipboard, filesystem, harvest, kerberos, screen_input, screen_stream, screenshot, transfer,
};
use crate::Database;

impl CommandDispatcher {
    /// Register handlers for I/O commands: Fs, Screenshot, Harvest, Transfer, Kerberos,
    /// MemFile, PackageDropped.
    #[allow(clippy::too_many_arguments)]
    pub fn register_io_handlers(
        &mut self,
        registry: AgentRegistry,
        events: EventBus,
        database: Database,
        downloads: DownloadTracker,
        _sockets: SocketRelayManager,
        _pivot_dispatch_depth: usize,
        _max_pivot_chain_depth: usize,
    ) {
        let fs_registry = registry.clone();
        let fs_events = events.clone();
        let fs_database = database.clone();
        let fs_downloads = downloads.clone();
        let fs_chunks = super::global_bof_chunk_tracker();
        self.register_handler(
            u32::from(DemonCommand::CommandFs),
            move |agent_id, request_id, payload| {
                let registry = fs_registry.clone();
                let database = fs_database.clone();
                let events = fs_events.clone();
                let downloads = fs_downloads.clone();
                let chunks = fs_chunks.clone();
                Box::pin(async move {
                    if assembly::is_chunk_frame(&payload) {
                        return assembly::handle_chunk_callback(
                            &registry, &database, &events, &downloads, &chunks, agent_id,
                            request_id, &payload,
                        )
                        .await;
                    }
                    filesystem::handle_filesystem_callback(
                        &registry, &database, &events, &downloads, agent_id, request_id, &payload,
                    )
                    .await
                })
            },
        );

        let screenshot_registry = registry.clone();
        let screenshot_events = events.clone();
        let screenshot_database = database.clone();
        self.register_handler(
            u32::from(DemonCommand::CommandScreenshot),
            move |agent_id, request_id, payload| {
                let registry = screenshot_registry.clone();
                let database = screenshot_database.clone();
                let events = screenshot_events.clone();
                Box::pin(async move {
                    screenshot::handle_screenshot_callback(
                        &registry, &database, &events, agent_id, request_id, &payload,
                    )
                    .await
                })
            },
        );

        // 2590 屏幕流：只进独立帧通道，不写库、不发 EventBus。
        let screen_frames = crate::frame_sink::FrameSink::global().clone();
        self.register_handler(
            u32::from(DemonCommand::CommandScreenStream),
            move |agent_id, request_id, payload| {
                let hub = screen_frames.clone();
                Box::pin(async move {
                    screen_stream::handle_screen_stream_callback(
                        &hub, agent_id, request_id, &payload,
                    )
                    .await
                })
            },
        );

        // 2600 输入注入：agent 回执只做记录，不写库、不发 EventBus。
        self.register_handler(
            u32::from(DemonCommand::CommandInput),
            move |agent_id, request_id, payload| {
                Box::pin(async move {
                    screen_input::handle_screen_input_callback(agent_id, request_id, &payload).await
                })
            },
        );

        // 2610 剪切板：回执要落库，前端刷新后仍能看到读到的文本或失败原因。
        let clipboard_registry = registry.clone();
        let clipboard_events = events.clone();
        let clipboard_database = database.clone();
        self.register_handler(
            u32::from(DemonCommand::CommandClipboard),
            move |agent_id, request_id, payload| {
                let registry = clipboard_registry.clone();
                let database = clipboard_database.clone();
                let events = clipboard_events.clone();
                Box::pin(async move {
                    clipboard::handle_clipboard_callback(
                        &registry, &database, &events, agent_id, request_id, &payload,
                    )
                    .await
                })
            },
        );

        let harvest_registry = registry.clone();
        let harvest_events = events.clone();
        let harvest_database = database.clone();
        self.register_handler(
            u32::from(DemonCommand::CommandHarvest),
            move |agent_id, request_id, payload| {
                let registry = harvest_registry.clone();
                let database = harvest_database.clone();
                let events = harvest_events.clone();
                Box::pin(async move {
                    harvest::handle_harvest_callback(
                        &registry, &database, &events, agent_id, request_id, &payload,
                    )
                    .await
                })
            },
        );

        let transfer_events = events.clone();
        let transfer_downloads = downloads.clone();
        self.register_handler(
            u32::from(DemonCommand::CommandTransfer),
            move |agent_id, request_id, payload| {
                let events = transfer_events.clone();
                let downloads = transfer_downloads.clone();
                Box::pin(async move {
                    transfer::handle_transfer_callback(
                        &events, &downloads, agent_id, request_id, &payload,
                    )
                    .await
                })
            },
        );

        // Kerberos：回执要落库（P27），因此需要 registry 取任务上下文、database 写记录。
        let kerberos_registry = registry.clone();
        let kerberos_events = events.clone();
        let kerberos_database = database.clone();
        self.register_handler(
            u32::from(DemonCommand::CommandKerberos),
            move |agent_id, request_id, payload| {
                let registry = kerberos_registry.clone();
                let database = kerberos_database.clone();
                let events = kerberos_events.clone();
                Box::pin(async move {
                    kerberos::handle_kerberos_callback(
                        &registry, &database, &events, agent_id, request_id, &payload,
                    )
                    .await
                })
            },
        );

        let mem_file_events = events.clone();
        self.register_handler(
            u32::from(DemonCommand::CommandMemFile),
            move |agent_id, request_id, payload| {
                let events = mem_file_events.clone();
                Box::pin(async move {
                    transfer::handle_mem_file_callback(&events, agent_id, request_id, &payload)
                        .await
                })
            },
        );

        let package_dropped_events = events.clone();
        self.register_handler(
            u32::from(DemonCommand::CommandPackageDropped),
            move |agent_id, request_id, payload| {
                let events = package_dropped_events.clone();
                Box::pin(async move {
                    transfer::handle_package_dropped_callback(
                        &events, agent_id, request_id, &payload,
                    )
                    .await
                })
            },
        );
    }
}
