//! AMSI / ETW 硬件断点（hwbp）绕过。
//!
//! 这是 Archon `HwBpEngine.c` / `HwBpExceptions.c` 的 Rust 移植版。与
//! [`crate::bypass`] 的内存补丁不同，本模块**不修改任何代码页**：它把
//! `AmsiScanBuffer` 与 `NtTraceEvent` 的入口地址写进当前线程的调试寄存器
//! Dr0 / Dr1，再通过向量化异常处理器（VEH）在函数入口处截获执行。
//!
//! ## 执行模型
//!
//! 1. 解析目标函数地址，把地址发布到无锁原子变量；
//! 2. 注册进程级 VEH；
//! 3. 对**当前线程**设置 Dr0 / Dr1 / Dr7（局部启用位 + 执行断点）；
//! 4. 目标函数被调用时内核触发 `STATUS_SINGLE_STEP`；
//! 5. 处理器把返回地址弹到 `Rip`，并按目标伪造返回值；
//! 6. 调用返回后清除 Dr 寄存器并注销 VEH。
//!
//! Dr0-Dr3 是线程级寄存器。Specter 的 `execute-assembly` 在单个工作线程里
//! 安装和清除，因此断点只影响这一条执行流，不会污染 Tokio 线程池里的其它
//! 线程。多个 execute-assembly 并发时，每个线程各有一份 Dr 状态；VEH 使用
//! 全局函数地址分发，互不冲突。
//!
//! ## 与 Archon 的差异
//!
//! Archon 在异常处理器里先禁用断点、调用伪造函数、再重新启用；本实现直接
//! 修改 `Rip` / `Rsp` 并返回 `EXCEPTION_CONTINUE_EXECUTION`，不需要在
//! 异常上下文里再次调用 `NtSetContextThread`。语义相同，异常路径更短。
//!
//! 失败策略与 Archon 不同：`hwbp` 模式下断点装不上不再终止本次
//! execute-assembly，而是交由 `dotnet::assembly::install_bypass` 降级到
//! [`crate::bypass`] 的内存补丁；两条路都失败才放弃执行。
//!
//! 非 Windows 构建（Linux CI 交叉编译）下全部是 no-op，返回 0 个目标。

use thiserror::Error;
use tracing::error;

/// Windows `STATUS_SINGLE_STEP`：硬件断点命中时内核报告的异常码。
pub const STATUS_SINGLE_STEP: u32 = 0x8000_0004;

/// VEH 返回值：让 Windows 用修改后的上下文继续执行。
pub const EXCEPTION_CONTINUE_EXECUTION: i32 = -1;

/// VEH 返回值：不是本处理器负责的异常，交给下一个处理器。
pub const EXCEPTION_CONTINUE_SEARCH: i32 = 0;

/// `AmsiScanBuffer` 伪造返回值 `E_INVALIDARG`。
///
/// AMSI 收到无效参数后不会扫描缓冲区，等价于 Archon 的 `Rax = 0x80070057`。
pub const AMSI_STUB_RETURN: u64 = 0x8007_0057;

/// `NtTraceEvent` 伪造返回值 `STATUS_SUCCESS`。
///
/// 与内存补丁 `xor eax, eax; ret` 保持一致：调用方认为事件已写入。
pub const ETW_STUB_RETURN: u64 = 0;

/// 第 5 个整数参数在函数入口处的栈偏移（字节）。
///
/// x64 Windows 调用约定：前 4 个参数在 RCX/RDX/R8/R9，第 5 个参数位于
/// `[Rsp + 0x28]`。进入函数时 Rsp 指向返回地址，因此偏移是 40 字节。
pub const ARG5_STACK_OFFSET: u64 = 40;

/// 模拟 `ret` 时从栈上弹出的字节数（x64 返回地址为 8 字节）。
pub const STACK_POP_BYTES: u64 = 8;

/// Dr7 中每个槽位的局部启用位宽度（1 位）。
const DR7_ENABLE_BITS_PER_SLOT: usize = 2;

/// Dr7 中每个槽位的 RW / LEN 配置位起始偏移。
const DR7_CONFIG_BASE_SHIFT: usize = 16;

/// Dr7 中每个槽位的 RW / LEN 配置位宽度（RW 2 位 + LEN 2 位）。
const DR7_CONFIG_BITS_PER_SLOT: usize = 4;

/// Dr7 支持的调试寄存器槽位数量（Dr0-Dr3）。
pub const DR7_SLOT_COUNT: usize = 4;

/// AMSI 使用 Dr0。
pub const SLOT_AMSI: usize = 0;

/// ETW 使用 Dr1。
pub const SLOT_ETW: usize = 1;

/// 本模块能够截获的目标函数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HwbpTarget {
    /// `AmsiScanBuffer`。
    Amsi,
    /// `NtTraceEvent`。
    Etw,
}

/// hwbp 安装 / 恢复过程中可能出现的错误。
#[derive(Debug, Error)]
pub enum HwbpError {
    /// 模块句柄为空。
    #[error("failed to get module handle for {0}")]
    Module(&'static str),
    /// 导出函数地址为空。
    #[error("failed to resolve function {0}")]
    Proc(&'static str),
    /// AMSI 与 ETW 都不可用。
    #[error("no hwbp target could be resolved")]
    NoTargets,
    /// `GetThreadContext` 失败，附带 Win32 last-error。
    #[error("GetThreadContext failed (last_error={0})")]
    GetThreadContext(u32),
    /// `SetThreadContext` 失败，附带 Win32 last-error。
    #[error("SetThreadContext failed (last_error={0})")]
    SetThreadContext(u32),
    /// `AddVectoredExceptionHandler` 失败，附带 Win32 last-error。
    #[error("AddVectoredExceptionHandler failed (last_error={0})")]
    AddVectoredExceptionHandler(u32),
}

/// 在 Dr7 中为指定槽位打开局部执行断点。
///
/// 执行断点要求 RW=00、LEN=00，所以先清掉该槽位的 4 个配置位，再设置
/// `L<slot>`。非法槽位直接返回原值，避免移位越界。
pub fn dr7_enable(dr7: u64, slot: usize) -> u64 {
    if slot >= DR7_SLOT_COUNT {
        return dr7;
    }
    let enable_shift = slot * DR7_ENABLE_BITS_PER_SLOT;
    let config_shift = DR7_CONFIG_BASE_SHIFT + slot * DR7_CONFIG_BITS_PER_SLOT;
    let config_mask = 0b1111_u64 << config_shift;
    (dr7 & !config_mask) | (1_u64 << enable_shift)
}

/// 在 Dr7 中关闭指定槽位，并清掉它的 RW / LEN 配置。
pub fn dr7_disable(dr7: u64, slot: usize) -> u64 {
    if slot >= DR7_SLOT_COUNT {
        return dr7;
    }
    let enable_shift = slot * DR7_ENABLE_BITS_PER_SLOT;
    let config_shift = DR7_CONFIG_BASE_SHIFT + slot * DR7_CONFIG_BITS_PER_SLOT;
    let config_mask = 0b1111_u64 << config_shift;
    dr7 & !(1_u64 << enable_shift) & !config_mask
}

/// 判断 Dr7 中指定槽位是否已启用。
pub fn dr7_is_enabled(dr7: u64, slot: usize) -> bool {
    if slot >= DR7_SLOT_COUNT {
        return false;
    }
    dr7 & (1_u64 << (slot * DR7_ENABLE_BITS_PER_SLOT)) != 0
}

/// 清理上一次同线程会话遗留在调试寄存器里的本模块断点。
///
/// 入参是刚读到的 Dr0 / Dr1 / Dr7，以及旧会话发布的两个目标地址
/// （0 表示没有残留会话）。返回值是应当作为“安装前状态”保存的三元组：
/// 地址与旧目标一致、且该槽位仍处于启用状态的槽位会被清零并关闭启用位，
/// 其余位原样保留。
///
/// 不这样做的话，残留断点会被当成用户原有的调试状态；本次会话恢复时
/// 再把它写回，断点就永久留在这条线程上了。
pub fn sanitize_saved_debug_registers(
    mut dr0: u64,
    mut dr1: u64,
    mut dr7: u64,
    leaked_amsi: usize,
    leaked_etw: usize,
) -> (u64, u64, u64) {
    if leaked_amsi != 0 && dr0 == leaked_amsi as u64 && dr7_is_enabled(dr7, SLOT_AMSI) {
        dr0 = 0;
        dr7 = dr7_disable(dr7, SLOT_AMSI);
    }
    if leaked_etw != 0 && dr1 == leaked_etw as u64 && dr7_is_enabled(dr7, SLOT_ETW) {
        dr1 = 0;
        dr7 = dr7_disable(dr7, SLOT_ETW);
    }
    (dr0, dr1, dr7)
}

/// 根据异常码与异常地址判断应由哪个目标处理。
///
/// 只接受单步异常，且地址必须精确命中已解析的 AMSI / ETW 入口。其它异常
/// （包括访问违例、断点指令异常）一律返回 `None`，交给后续处理器。
pub fn should_handle(
    exception_code: u32,
    exception_address: usize,
    amsi_address: Option<usize>,
    etw_address: Option<usize>,
) -> Option<HwbpTarget> {
    if exception_code != STATUS_SINGLE_STEP {
        return None;
    }
    if amsi_address == Some(exception_address) {
        return Some(HwbpTarget::Amsi);
    }
    if etw_address == Some(exception_address) {
        return Some(HwbpTarget::Etw);
    }
    None
}

/// 一次硬件断点会话。
///
/// 必须在目标函数被调用的同一线程上 [`install`](Self::install)，并在调用
/// 返回后调用 [`restore`](Self::restore)。`Drop` 也会兜底清除，避免异常
/// 展开时把 Dr 寄存器留在进程里。
pub struct HwbpSession {
    #[cfg(windows)]
    inner: imp::WindowsHwbpSession,
    #[cfg(not(windows))]
    installed_targets: usize,
}

impl HwbpSession {
    /// 安装硬件断点。
    ///
    /// 返回的会话记录原始 Dr0 / Dr1 / Dr7，恢复时原样写回。AMSI 模块可能
    /// 尚未加载：此时只安装 ETW 断点；两个目标都不可用才报错。
    #[cfg(windows)]
    pub fn install() -> Result<Self, HwbpError> {
        imp::install().map(|inner| Self { inner })
    }

    /// 非 Windows 下不执行任何操作。
    #[cfg(not(windows))]
    pub fn install() -> Result<Self, HwbpError> {
        Ok(Self { installed_targets: 0 })
    }

    /// 本次成功安装的断点数量（0、1 或 2）。
    pub fn target_count(&self) -> usize {
        #[cfg(windows)]
        {
            self.inner.installed_targets
        }
        #[cfg(not(windows))]
        {
            self.installed_targets
        }
    }

    /// 清除调试寄存器并注销 VEH。可重复调用。
    ///
    /// 返回 `Err` 表示调试寄存器没写回去：此时 VEH 与保存值仍然保留，
    /// 残留断点继续被处理器接管，可以再次调用本方法重试。
    pub fn restore(&mut self) -> Result<(), HwbpError> {
        #[cfg(windows)]
        {
            imp::restore(&mut self.inner)
        }
        #[cfg(not(windows))]
        {
            self.installed_targets = 0;
            Ok(())
        }
    }
}

impl Drop for HwbpSession {
    fn drop(&mut self) {
        // 显式 restore 的调用方负责记录业务错误；这里再做一次兜底。
        // 兜底也失败就必须留日志：会话随即丢弃，VEH 会一直留到进程退出，
        // 但残留断点仍被它接管，比默默放手后崩进程安全。
        if let Err(error) = self.restore() {
            error!(%error, "hwbp: 会话释放时恢复调试寄存器失败，保留 VEH 兜住残留断点");
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    use std::ffi::{CStr, c_void};
    use std::mem::zeroed;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use windows_sys::Win32::Foundation::{FALSE, GetLastError};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, CONTEXT, CONTEXT_DEBUG_REGISTERS_AMD64, EXCEPTION_POINTERS,
        GetThreadContext, SetThreadContext,
    };
    use windows_sys::Win32::System::LibraryLoader::{
        GetModuleHandleA, GetProcAddress, LoadLibraryA,
    };
    use windows_sys::Win32::System::Threading::GetCurrentThread;

    use super::{
        AMSI_STUB_RETURN, ARG5_STACK_OFFSET, DR7_SLOT_COUNT, ETW_STUB_RETURN,
        EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, HwbpError, HwbpTarget, SLOT_AMSI,
        SLOT_ETW, STACK_POP_BYTES, dr7_disable, dr7_enable, sanitize_saved_debug_registers,
        should_handle,
    };

    /// 把 VEH 插到调用链最前面，优先于其它异常处理器看到断点。
    const VEH_FIRST: u32 = 1;

    /// 当前进程里已解析的 AMSI 入口地址；0 表示不可用。
    static AMSI_TARGET: AtomicUsize = AtomicUsize::new(0);

    /// 当前进程里已解析的 ETW 入口地址；0 表示不可用。
    static ETW_TARGET: AtomicUsize = AtomicUsize::new(0);

    /// 并发会话计数：最后一个会话恢复时才清空全局地址。
    static ACTIVE_SESSIONS: AtomicUsize = AtomicUsize::new(0);

    // windows-sys 0.59 没有导出 RemoveVectoredExceptionHandler，手写声明。
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn RemoveVectoredExceptionHandler(handle: *mut c_void) -> u32;
    }

    /// Windows `CONTEXT` 必须放在 16 字节对齐的缓冲区里。
    ///
    /// `windows-sys` 0.59 的 `CONTEXT` 只标了 `#[repr(C)]`，内部的 `M128A`
    /// 也没有继承 C 头文件里的 `DECLSPEC_ALIGN(16)`，所以 Rust 侧
    /// `align_of::<CONTEXT>()` 只有 8。把这种栈变量直接传给
    /// `GetThreadContext` 会返回 `ERROR_NOACCESS`（998），硬件断点因此装不上。
    /// 这里包一层显式 16 字节对齐的容器，保证内核看到合法指针。
    #[repr(C, align(16))]
    pub(super) struct AlignedContext {
        /// 真正的线程上下文；只通过 `GetThreadContext` / `SetThreadContext` 读写。
        pub(super) context: CONTEXT,
    }

    impl AlignedContext {
        /// 全零初始化；调用方随后按需设置 `ContextFlags` 与 Dr 寄存器。
        pub(super) fn zeroed() -> Self {
            // SAFETY: CONTEXT 是 POD，全零是合法状态。
            Self { context: unsafe { zeroed() } }
        }
    }

    /// Windows 侧会话状态。
    pub(super) struct WindowsHwbpSession {
        /// `AddVectoredExceptionHandler` 返回的句柄。
        veh_handle: *mut c_void,
        /// 安装前的 Dr0，恢复时写回。
        saved_dr0: u64,
        /// 安装前的 Dr1，恢复时写回。
        saved_dr1: u64,
        /// 安装前的 Dr7，恢复时写回。
        saved_dr7: u64,
        /// 实际安装的断点数量。
        pub(super) installed_targets: usize,
        /// 是否仍持有 Dr / VEH 资源。
        active: bool,
    }

    /// 解析 `AmsiScanBuffer`；模块不存在时返回 0。
    fn resolve_amsi() -> usize {
        // SAFETY: LoadLibraryA / GetProcAddress 是稳定的 Win32 API；
        // 传入的都是静态 NUL 结尾字符串字面量。
        unsafe {
            let module = LoadLibraryA(c"amsi.dll".as_ptr().cast());
            if module.is_null() {
                return 0;
            }
            resolve_export(module, c"AmsiScanBuffer")
        }
    }

    /// 解析 ntdll 的 `NtTraceEvent`。
    fn resolve_etw() -> Result<usize, HwbpError> {
        // SAFETY: GetModuleHandleA 只查询已加载模块；ntdll 必然存在。
        unsafe {
            let module = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
            if module.is_null() {
                return Err(HwbpError::Module("ntdll.dll"));
            }
            let address = resolve_export(module, c"NtTraceEvent");
            if address == 0 {
                return Err(HwbpError::Proc("NtTraceEvent"));
            }
            Ok(address)
        }
    }

    /// 从模块导出表取函数地址，失败返回 0。
    ///
    /// # Safety
    /// `module` 必须是有效的 HMODULE，`name` 必须是合法的 C 字符串。
    unsafe fn resolve_export(module: *mut c_void, name: &CStr) -> usize {
        match GetProcAddress(module, name.as_ptr().cast()) {
            Some(function) => function as usize,
            None => 0,
        }
    }

    /// 安装 VEH 与当前线程的 Dr0 / Dr1 / Dr7。
    pub(super) fn install() -> Result<WindowsHwbpSession, HwbpError> {
        let amsi = resolve_amsi();
        let etw = resolve_etw()?;
        if amsi == 0 && etw == 0 {
            return Err(HwbpError::NoTargets);
        }

        // 上一次同线程会话如果恢复失败，这两个原子不会被清空。先读出旧值：
        // 下面用它识别 Dr 里残留的本模块断点，避免把残留当成“安装前状态”。
        let leaked_amsi = AMSI_TARGET.load(Ordering::SeqCst);
        let leaked_etw = ETW_TARGET.load(Ordering::SeqCst);

        AMSI_TARGET.store(amsi, Ordering::SeqCst);
        ETW_TARGET.store(etw, Ordering::SeqCst);
        ACTIVE_SESSIONS.fetch_add(1, Ordering::SeqCst);

        // SAFETY: 注册的是本模块内签名为 PVECTORED_EXCEPTION_HANDLER 的
        // 静态函数；句柄非空时在 restore 中配对注销。
        let veh_handle = unsafe { AddVectoredExceptionHandler(VEH_FIRST, Some(vectored_handler)) };
        if veh_handle.is_null() {
            let error = unsafe { GetLastError() };
            release_global_state();
            return Err(HwbpError::AddVectoredExceptionHandler(error));
        }

        // SAFETY: GetCurrentThread 返回伪句柄，GetThreadContext /
        // SetThreadContext 接受它；缓冲区来自 AlignedContext，满足 16 字节对齐。
        unsafe {
            let thread = GetCurrentThread();
            let mut holder = AlignedContext::zeroed();
            let context = &mut holder.context;
            context.ContextFlags = CONTEXT_DEBUG_REGISTERS_AMD64;
            if GetThreadContext(thread, context) == FALSE {
                let error = GetLastError();
                RemoveVectoredExceptionHandler(veh_handle);
                release_global_state();
                return Err(HwbpError::GetThreadContext(error));
            }

            // 上一次同线程会话 restore 失败会把这几个寄存器留在原地；
            // 先剔除本模块自己的残留，再当作“安装前状态”保存。
            let (saved_dr0, saved_dr1, saved_dr7) = sanitize_saved_debug_registers(
                context.Dr0,
                context.Dr1,
                context.Dr7,
                leaked_amsi,
                leaked_etw,
            );
            let mut dr7 = saved_dr7;
            // 只清空本模块会用到的两个槽位，保留 Dr2 / Dr3 的外部配置。
            for slot in [SLOT_AMSI, SLOT_ETW] {
                if slot < DR7_SLOT_COUNT {
                    dr7 = dr7_disable(dr7, slot);
                }
            }
            if amsi != 0 {
                dr7 = dr7_enable(dr7, SLOT_AMSI);
            }
            if etw != 0 {
                dr7 = dr7_enable(dr7, SLOT_ETW);
            }

            context.Dr0 = amsi as u64;
            context.Dr1 = etw as u64;
            context.Dr7 = dr7;
            context.ContextFlags = CONTEXT_DEBUG_REGISTERS_AMD64;
            if SetThreadContext(thread, context) == FALSE {
                let error = GetLastError();
                RemoveVectoredExceptionHandler(veh_handle);
                release_global_state();
                return Err(HwbpError::SetThreadContext(error));
            }

            let installed_targets = usize::from(amsi != 0) + usize::from(etw != 0);
            Ok(WindowsHwbpSession {
                veh_handle,
                saved_dr0,
                saved_dr1,
                saved_dr7,
                installed_targets,
                active: true,
            })
        }
    }

    /// 恢复原始 Dr 寄存器并注销 VEH。
    ///
    /// 顺序不能反：只有调试寄存器成功写回，才注销 VEH。写回失败说明
    /// Dr0 / Dr1 还挂着执行断点，此时注销 VEH 会让下一次命中目标函数变成
    /// 无人接管的单步异常，植入体当场崩溃。因此失败时保留句柄、保留
    /// `active` 与保存值：调用方可以重试，残留断点也仍被处理器兜住。
    pub(super) fn restore(session: &mut WindowsHwbpSession) -> Result<(), HwbpError> {
        if !session.active {
            return Ok(());
        }

        // SAFETY: 与 install 在同一线程调用；恢复的是 install 保存的原值。
        let context_result = unsafe {
            let thread = GetCurrentThread();
            let mut holder = AlignedContext::zeroed();
            let context = &mut holder.context;
            context.ContextFlags = CONTEXT_DEBUG_REGISTERS_AMD64;
            if GetThreadContext(thread, context) == FALSE {
                Err(HwbpError::GetThreadContext(GetLastError()))
            } else {
                context.Dr0 = session.saved_dr0;
                context.Dr1 = session.saved_dr1;
                context.Dr7 = session.saved_dr7;
                context.ContextFlags = CONTEXT_DEBUG_REGISTERS_AMD64;
                if SetThreadContext(thread, context) == FALSE {
                    Err(HwbpError::SetThreadContext(GetLastError()))
                } else {
                    Ok(())
                }
            }
        };

        // 写回失败：VEH 与 active 原样保留。Drop 里还会再兜底试一次，
        // 在此之前残留断点仍由已注册的处理器接管，不会产生裸异常。
        context_result?;

        // SAFETY: 句柄由 AddVectoredExceptionHandler 返回，只注销一次。
        unsafe {
            if !session.veh_handle.is_null() {
                RemoveVectoredExceptionHandler(session.veh_handle);
                session.veh_handle = std::ptr::null_mut();
            }
        }
        session.active = false;
        release_global_state();
        Ok(())
    }

    /// 会话释放时递减计数；最后一个会话清空目标地址。
    fn release_global_state() {
        if ACTIVE_SESSIONS.fetch_sub(1, Ordering::SeqCst) <= 1 {
            ACTIVE_SESSIONS.store(0, Ordering::SeqCst);
            AMSI_TARGET.store(0, Ordering::SeqCst);
            ETW_TARGET.store(0, Ordering::SeqCst);
        }
    }

    /// 在异常上下文里关掉指定目标对应的 Dr 槽位。
    ///
    /// 只在处理器判定无法安全模拟本次调用时使用：先关断点，再让异常继续
    /// 传播，避免同一条指令反复触发单步。改动会随上下文传给后续处理器，
    /// 由它们决定是否恢复执行。
    pub(super) fn disable_slot_in_context(context: *mut CONTEXT, target: HwbpTarget) {
        let slot = match target {
            // AMSI 固定在 Dr0，ETW 固定在 Dr1。
            HwbpTarget::Amsi => SLOT_AMSI,
            HwbpTarget::Etw => SLOT_ETW,
        };
        // SAFETY: 调用方保证 context 非空，且来自 VEH 提供的合法 CONTEXT。
        unsafe {
            (*context).Dr7 = dr7_disable((*context).Dr7, slot);
        }
    }

    /// 向量化异常处理器。
    ///
    /// 这里运行在异常分发路径上：不分配内存、不加锁、不 panic。任何无法
    /// 识别的上下文都返回 `EXCEPTION_CONTINUE_SEARCH`，避免影响宿主进程。
    unsafe extern "system" fn vectored_handler(info: *mut EXCEPTION_POINTERS) -> i32 {
        if info.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let record = (*info).ExceptionRecord;
        let context = (*info).ContextRecord;
        if record.is_null() || context.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }

        let amsi = match AMSI_TARGET.load(Ordering::Acquire) {
            0 => None,
            address => Some(address),
        };
        let etw = match ETW_TARGET.load(Ordering::Acquire) {
            0 => None,
            address => Some(address),
        };
        let Some(target) = should_handle(
            (*record).ExceptionCode as u32,
            (*record).ExceptionAddress as usize,
            amsi,
            etw,
        ) else {
            return EXCEPTION_CONTINUE_SEARCH;
        };

        let rsp = (*context).Rsp as usize;
        if rsp == 0 {
            // 上下文不完整，无法安全模拟返回。先关掉这个槽位再交给后续
            // 处理器：否则同一条指令会反复触发单步，把进程拖死在异常里。
            disable_slot_in_context(context, target);
            return EXCEPTION_CONTINUE_SEARCH;
        }
        // SAFETY: 硬件断点只在目标函数入口命中，此时 Rsp 指向合法返回地址。
        let return_address = unsafe { *(rsp as *const u64) };
        if return_address == 0 {
            disable_slot_in_context(context, target);
            return EXCEPTION_CONTINUE_SEARCH;
        }

        match target {
            HwbpTarget::Amsi => {
                // 第 5 个参数是 amsiSession；清零后 AMSI 不会保存扫描上下文。
                // SAFETY: 偏移 40 字节落在当前函数调用帧的参数区内。
                unsafe {
                    let session_slot = (rsp as u64 + ARG5_STACK_OFFSET) as *mut u64;
                    *session_slot = 0;
                }
                (*context).Rax = AMSI_STUB_RETURN;
            }
            HwbpTarget::Etw => {
                (*context).Rax = ETW_STUB_RETURN;
            }
        }

        (*context).Rip = return_address;
        (*context).Rsp = rsp as u64 + STACK_POP_BYTES;
        EXCEPTION_CONTINUE_EXECUTION
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// P21 回归：`windows-sys` 的 `CONTEXT` 只有 8 字节对齐，直接放进栈变量
    /// 会让 `GetThreadContext` 返回 `ERROR_NOACCESS`（998）。这里验证包装体
    /// 满足 16 字节对齐，并且内核真的接受这个指针。
    #[cfg(windows)]
    #[test]
    #[allow(unsafe_code)]
    fn aligned_context_buffer_is_accepted_by_get_thread_context() {
        use windows_sys::Win32::Foundation::FALSE;
        use windows_sys::Win32::System::Diagnostics::Debug::{
            CONTEXT_DEBUG_REGISTERS_AMD64, GetThreadContext,
        };
        use windows_sys::Win32::System::Threading::GetCurrentThread;

        assert_eq!(
            std::mem::align_of::<imp::AlignedContext>(),
            16,
            "CONTEXT 缓冲区必须 16 字节对齐，否则 GetThreadContext 返回 998"
        );

        let mut holder = imp::AlignedContext::zeroed();
        holder.context.ContextFlags = CONTEXT_DEBUG_REGISTERS_AMD64;
        // SAFETY: 只读取当前线程的调试寄存器，不修改任何状态。
        let accepted = unsafe { GetThreadContext(GetCurrentThread(), &mut holder.context) };
        assert_ne!(accepted, FALSE, "对齐后的缓冲区必须被 GetThreadContext 接受");
    }

    #[test]
    fn dr7_enable_sets_execute_breakpoints_for_dr0_and_dr1() {
        assert_eq!(dr7_enable(0, SLOT_AMSI), 1);
        assert_eq!(dr7_enable(0, SLOT_ETW), 4);
    }

    #[test]
    fn dr7_enable_clears_existing_rw_len_configuration() {
        // 槽位 0 预先塞入 RW=11、LEN=11，启用后必须回到执行断点要求的 00/00；
        // 槽位 1（ETW）不在本次调用范围内，配置位必须原样保留。
        let dirty = (0b1111_u64 << 16) | (0b1111_u64 << 20);
        let enabled = dr7_enable(dirty, SLOT_AMSI);
        assert_eq!(enabled & (0b1111_u64 << 16), 0);
        assert_eq!(enabled & (0b1111_u64 << 20), 0b1111_u64 << 20);
        assert!(dr7_is_enabled(enabled, SLOT_AMSI));
    }

    #[test]
    fn dr7_disable_clears_enable_and_config_bits_only_for_that_slot() {
        let dr7 = dr7_enable(dr7_enable(0, SLOT_AMSI), SLOT_ETW);
        let after = dr7_disable(dr7, SLOT_AMSI);
        assert!(!dr7_is_enabled(after, SLOT_AMSI));
        assert!(dr7_is_enabled(after, SLOT_ETW));
        assert_eq!(dr7_disable(after, SLOT_ETW), 0);
    }

    #[test]
    fn dr7_rejects_out_of_range_slots_without_panicking() {
        assert_eq!(dr7_enable(0x1234, DR7_SLOT_COUNT), 0x1234);
        assert_eq!(dr7_disable(0x1234, DR7_SLOT_COUNT), 0x1234);
        assert!(!dr7_is_enabled(0xFFFF, DR7_SLOT_COUNT));
    }

    /// 残留清理只动“地址匹配且仍启用”的槽位，其它位一律保留。
    #[test]
    fn sanitize_saved_debug_registers_clears_only_matching_leftover_slots() {
        let amsi = 0x7FFA_0000_1000_usize;
        let etw = 0x7FFA_0000_2000_usize;
        // 槽位 0 残留本模块的 AMSI 断点；槽位 1 是外部（例如真实调试器）
        // 留下的另一个地址，必须原样保留。
        let dr7 = dr7_enable(dr7_enable(0, SLOT_AMSI), SLOT_ETW);
        let (dr0, dr1, after) = sanitize_saved_debug_registers(amsi as u64, 0x1234, dr7, amsi, etw);
        assert_eq!(dr0, 0, "残留的 AMSI 地址必须清零");
        assert_eq!(dr1, 0x1234, "不属于本模块的 Dr1 必须保留");
        assert!(!dr7_is_enabled(after, SLOT_AMSI));
        assert!(dr7_is_enabled(after, SLOT_ETW), "外部槽位不能被关闭");
    }

    /// 没有残留会话（原子为 0）时，读到的调试寄存器必须一个字都不改。
    #[test]
    fn sanitize_saved_debug_registers_keeps_state_without_leak() {
        let dr7 = dr7_enable(dr7_enable(0, SLOT_AMSI), SLOT_ETW);
        assert_eq!(
            sanitize_saved_debug_registers(0x1111, 0x2222, dr7, 0, 0),
            (0x1111, 0x2222, dr7)
        );
    }

    /// 地址相同但槽位没启用，说明不是本模块装的断点，不能动。
    #[test]
    fn sanitize_saved_debug_registers_ignores_disabled_slots() {
        let amsi = 0x7FFA_0000_1000_usize;
        let dr7 = dr7_disable(0, SLOT_AMSI);
        assert_eq!(
            sanitize_saved_debug_registers(amsi as u64, 0, dr7, amsi, 0),
            (amsi as u64, 0, dr7)
        );
    }

    /// 异常上下文里关槽位只能影响指定目标，另一个目标保持启用。
    #[cfg(windows)]
    #[test]
    fn disable_slot_in_context_clears_only_requested_slot() {
        let mut holder = imp::AlignedContext::zeroed();
        holder.context.Dr7 = dr7_enable(dr7_enable(0, SLOT_AMSI), SLOT_ETW);
        imp::disable_slot_in_context(&mut holder.context, HwbpTarget::Amsi);
        assert!(!dr7_is_enabled(holder.context.Dr7, SLOT_AMSI));
        assert!(dr7_is_enabled(holder.context.Dr7, SLOT_ETW));
    }

    #[test]
    fn should_handle_accepts_only_single_step_at_known_addresses() {
        assert_eq!(
            should_handle(STATUS_SINGLE_STEP, 0x1000, Some(0x1000), Some(0x2000)),
            Some(HwbpTarget::Amsi)
        );
        assert_eq!(
            should_handle(STATUS_SINGLE_STEP, 0x2000, Some(0x1000), Some(0x2000)),
            Some(HwbpTarget::Etw)
        );
        assert_eq!(should_handle(STATUS_SINGLE_STEP, 0x3000, Some(0x1000), Some(0x2000)), None);
        assert_eq!(should_handle(0xC000_0005, 0x1000, Some(0x1000), Some(0x2000)), None);
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_install_is_a_noop() {
        let mut session = HwbpSession::install().expect("non-windows no-op");
        assert_eq!(session.target_count(), 0);
        session.restore().expect("non-windows restore");
    }
}
