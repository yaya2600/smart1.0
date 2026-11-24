use red_cell_common::demon::DemonCommand;

use super::{
    AgentRegistry, CommandDispatcher, DownloadTracker, EventBus, assembly, network, output,
    process, token, transfer,
};
use crate::Database;

impl CommandDispatcher {
    /// Register handlers for process/injection commands: Proc, PsImport, ProcPpidSpoof,
    /// InjectShellcode, InjectDll, SpawnDll.
    pub fn register_process_handlers(
        &mut self,
        registry: AgentRegistry,
        events: EventBus,
        database: Database,
        downloads: DownloadTracker,
    ) {
        // 进程与注入三件都可能以 BOF 分片形态回传；同一张表在本组内共享即可
        // （键是 agent + request + kind，不同命令不会互相覆盖）。
        let process_chunk_tracker = super::global_bof_chunk_tracker();

        let proc_registry = registry.clone();
        let proc_events = events.clone();
        let proc_database = database.clone();
        let proc_downloads = downloads.clone();
        let proc_chunks = process_chunk_tracker.clone();
        self.register_handler(
            u32::from(DemonCommand::CommandProc),
            move |agent_id, request_id, payload| {
                let registry = proc_registry.clone();
                let events = proc_events.clone();
                let database = proc_database.clone();
                let downloads = proc_downloads.clone();
                let chunks = proc_chunks.clone();
                Box::pin(async move {
                    if assembly::is_chunk_frame(&payload) {
                        return assembly::handle_chunk_callback(
                            &registry, &database, &events, &downloads, &chunks, agent_id,
                            request_id, &payload,
                        )
                        .await;
                    }
                    process::handle_process_command_callback(
                        &registry, &database, &events, agent_id, request_id, &payload,
                    )
                    .await
                })
            },
        );

        let ps_import_events = events.clone();
        self.register_handler(
            u32::from(DemonCommand::CommandPsImport),
            move |agent_id, request_id, payload| {
                let events = ps_import_events.clone();
                Box::pin(async move {
                    assembly::handle_ps_import_callback(&events, agent_id, request_id, &payload)
                        .await
                })
            },
        );

        let proc_ppid_registry = registry.clone();
        let proc_ppid_events = events.clone();
        let proc_ppid_database = database.clone();
        self.register_handler(
            u32::from(DemonCommand::CommandProcPpidSpoof),
            move |agent_id, request_id, payload| {
                let registry = proc_ppid_registry.clone();
                let events = proc_ppid_events.clone();
                let database = proc_ppid_database.clone();
                Box::pin(async move {
                    process::handle_proc_ppid_spoof_callback(
                        &registry, &database, &events, agent_id, request_id, &payload,
                    )
                    .await
                })
            },
        );

        let inject_registry = registry.clone();
        let inject_events = events.clone();
        let inject_database = database.clone();
        let inject_downloads = downloads.clone();
        let inject_chunks = process_chunk_tracker.clone();
        self.register_handler(
            u32::from(DemonCommand::CommandInjectShellcode),
            move |agent_id, request_id, payload| {
                let registry = inject_registry.clone();
                let events = inject_events.clone();
                let database = inject_database.clone();
                let downloads = inject_downloads.clone();
                let chunks = inject_chunks.clone();
                Box::pin(async move {
                    if assembly::is_chunk_frame(&payload) {
                        return assembly::handle_chunk_callback(
                            &registry, &database, &events, &downloads, &chunks, agent_id,
                            request_id, &payload,
                        )
                        .await;
                    }
                    process::handle_inject_shellcode_callback(
                        &registry, &database, &events, agent_id, request_id, &payload,
                    )
                    .await
                })
            },
        );

        let inject_dll_registry = registry.clone();
        let inject_dll_events = events.clone();
        let inject_dll_database = database.clone();
        let inject_dll_downloads = downloads.clone();
        let inject_dll_chunks = process_chunk_tracker.clone();
        self.register_handler(
            u32::from(DemonCommand::CommandInjectDll),
            move |agent_id, request_id, payload| {
                let registry = inject_dll_registry.clone();
                let events = inject_dll_events.clone();
                let database = inject_dll_database.clone();
                let downloads = inject_dll_downloads.clone();
                let chunks = inject_dll_chunks.clone();
                Box::pin(async move {
                    if assembly::is_chunk_frame(&payload) {
                        return assembly::handle_chunk_callback(
                            &registry, &database, &events, &downloads, &chunks, agent_id,
                            request_id, &payload,
                        )
                        .await;
                    }
                    process::handle_inject_dll_callback(
                        &registry, &database, &events, agent_id, request_id, &payload,
                    )
                    .await
                })
            },
        );

        let spawn_dll_registry = registry.clone();
        let spawn_dll_events = events.clone();
        let spawn_dll_database = database.clone();
        let spawn_dll_downloads = downloads.clone();
        let spawn_dll_chunks = process_chunk_tracker.clone();
        self.register_handler(
            u32::from(DemonCommand::CommandSpawnDll),
            move |agent_id, request_id, payload| {
                let registry = spawn_dll_registry.clone();
                let events = spawn_dll_events.clone();
                let database = spawn_dll_database.clone();
                let downloads = spawn_dll_downloads.clone();
                let chunks = spawn_dll_chunks.clone();
                Box::pin(async move {
                    if assembly::is_chunk_frame(&payload) {
                        return assembly::handle_chunk_callback(
                            &registry, &database, &events, &downloads, &chunks, agent_id,
                            request_id, &payload,
                        )
                        .await;
                    }
                    process::handle_spawn_dll_callback(
                        &registry, &database, &events, agent_id, request_id, &payload,
                    )
                    .await
                })
            },
        );
    }

    /// Register handlers for output/text-result commands: Output, Error, BeaconOutput, Token,
    /// InlineExecute, AssemblyInlineExecute, AssemblyListVersions, Job, Net, Config.
    pub fn register_output_handlers(
        &mut self,
        registry: AgentRegistry,
        events: EventBus,
        database: Database,
        downloads: DownloadTracker,
    ) {
        // 分片重组表必须在同一条命令的所有回调之间共享；
        // 每片新建一张表会导致永远凑不齐。
        let bof_chunk_tracker = super::global_bof_chunk_tracker();

        let command_output_registry = registry.clone();
        let command_output_events = events.clone();
        let command_output_database = database.clone();
        self.register_handler(
            u32::from(DemonCommand::CommandOutput),
            move |agent_id, request_id, payload| {
                let registry = command_output_registry.clone();
                let database = command_output_database.clone();
                let events = command_output_events.clone();
                Box::pin(async move {
                    output::handle_command_output_callback(
                        &registry, &database, &events, agent_id, request_id, &payload,
                    )
                    .await
                })
            },
        );

        let error_registry = registry.clone();
        let error_events = events.clone();
        let error_database = database.clone();
        self.register_handler(
            u32::from(DemonCommand::CommandError),
            move |agent_id, request_id, payload| {
                let registry = error_registry.clone();
                let events = error_events.clone();
                let database = error_database.clone();
                Box::pin(async move {
                    output::handle_command_error_callback(
                        &registry, &database, &events, agent_id, request_id, &payload,
                    )
                    .await
                })
            },
        );

        let beacon_registry = registry.clone();
        let beacon_events = events.clone();
        let beacon_database = database.clone();
        let beacon_downloads = downloads.clone();
        self.register_handler(
            u32::from(DemonCommand::BeaconOutput),
            move |agent_id, request_id, payload| {
                let registry = beacon_registry.clone();
                let database = beacon_database.clone();
                let events = beacon_events.clone();
                let downloads = beacon_downloads.clone();
                Box::pin(async move {
                    transfer::handle_beacon_output_callback(
                        &registry, &database, &events, &downloads, agent_id, request_id, &payload,
                    )
                    .await
                })
            },
        );

        let token_events = events.clone();
        self.register_handler(
            u32::from(DemonCommand::CommandToken),
            move |agent_id, request_id, payload| {
                let events = token_events.clone();
                Box::pin(async move {
                    token::handle_token_callback(&events, agent_id, request_id, &payload).await
                })
            },
        );

        let inline_execute_events = events.clone();
        let inline_execute_database = database.clone();
        let inline_execute_registry = registry.clone();
        let inline_execute_chunks = bof_chunk_tracker.clone();
        // 2530 / 2560 的分片重组结果要交给 transfer 的原生 handler，
        // 而它需要下载表；这里注入与 BeaconOutput 同一个共享实例。
        let inline_execute_downloads = downloads.clone();
        self.register_handler(
            u32::from(DemonCommand::CommandInlineExecute),
            move |agent_id, request_id, payload| {
                let events = inline_execute_events.clone();
                let database = inline_execute_database.clone();
                let registry = inline_execute_registry.clone();
                let chunks = inline_execute_chunks.clone();
                let downloads = inline_execute_downloads.clone();
                Box::pin(async move {
                    assembly::handle_inline_execute_callback_with_chunks(
                        &registry, &database, &events, &downloads, &chunks, agent_id, request_id,
                        &payload,
                    )
                    .await
                })
            },
        );

        let assembly_events = events.clone();
        self.register_handler(
            u32::from(DemonCommand::CommandAssemblyInlineExecute),
            move |agent_id, request_id, payload| {
                let events = assembly_events.clone();
                Box::pin(async move {
                    assembly::handle_assembly_inline_execute_callback(
                        &events, agent_id, request_id, &payload,
                    )
                    .await
                })
            },
        );

        let assembly_versions_events = events.clone();
        self.register_handler(
            u32::from(DemonCommand::CommandAssemblyListVersions),
            move |agent_id, request_id, payload| {
                let events = assembly_versions_events.clone();
                Box::pin(async move {
                    assembly::handle_assembly_list_versions_callback(
                        &events, agent_id, request_id, &payload,
                    )
                    .await
                })
            },
        );

        let job_events = events.clone();
        self.register_handler(
            u32::from(DemonCommand::CommandJob),
            move |agent_id, request_id, payload| {
                let events = job_events.clone();
                Box::pin(async move {
                    output::handle_job_callback(&events, agent_id, request_id, &payload).await
                })
            },
        );

        let net_events = events.clone();
        self.register_handler(
            u32::from(DemonCommand::CommandNet),
            move |agent_id, request_id, payload| {
                let events = net_events.clone();
                Box::pin(async move {
                    network::handle_net_callback(&events, agent_id, request_id, &payload).await
                })
            },
        );

        let config_registry = registry.clone();
        let config_events = events.clone();
        self.register_handler(
            u32::from(DemonCommand::CommandConfig),
            move |agent_id, request_id, payload| {
                let registry = config_registry.clone();
                let events = config_events.clone();
                Box::pin(async move {
                    output::handle_config_callback(
                        &registry, &events, agent_id, request_id, &payload,
                    )
                    .await
                })
            },
        );
    }
}
