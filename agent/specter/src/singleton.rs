//! 单例运行保护。
//!
//! Windows 上没有「进程锁文件」这种便宜手段：这里用命名互斥量
//! （`CreateMutexW`）实现。互斥量由内核持有，进程崩溃时自动释放，
//! 不会留下需要人工清理的锁文件。
//!
//! 命名规则：`Local\{6F1D2C3A-9B4E-4F7A-8C1D-2E5B7A9F0C31}`（GUID 形式，不携带品牌词）。
//! `Local\` 表示「当前登录会话」，
//! 同一台机器上不同用户各跑一个实例互不影响；同一用户重复启动时，
//! 第二个实例在建立网络连接之前就退出。

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    use std::ffi::c_void;

    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    /// 互斥量名称（GUID 形式，避免静态字符串指纹）。改名前请确认不会与
    /// Archon/Phantom 冲突。
    #[cfg(not(test))]
    const MUTEX_NAME: &str = "Local\\{6F1D2C3A-9B4E-4F7A-8C1D-2E5B7A9F0C31}";

    /// 单测专用互斥量名称：与产品实例隔离，避免本机正在运行的
    /// specter.exe 占住产品名导致单测误报 AlreadyRunning。
    #[cfg(test)]
    const MUTEX_NAME: &str = "Local\\{6F1D2C3A-9B4E-4F7A-8C1D-2E5B7A9F0C31}-test";

    /// 获取单例锁失败的原因。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum AcquireError {
        /// 已有同家族实例在运行。
        AlreadyRunning,
        /// Win32 调用失败，附带 `GetLastError()` 的原始错误码。
        Win32(u32),
    }

    /// 进程生命周期内持有的互斥量句柄。
    ///
    /// 字段不参与业务逻辑，只靠 `Drop` 关闭句柄；不要把它 `mem::forget`，
    /// 否则进程退出前其他实例无法启动。
    pub struct InstanceGuard {
        /// `CreateMutexW` 返回的内核句柄；0 表示无效。
        handle: *mut c_void,
    }

    // SAFETY: 句柄只在内核侧引用计数，跨线程移动不会产生数据竞争；
    // `Drop` 只调用一次 `CloseHandle`。
    unsafe impl Send for InstanceGuard {}

    impl InstanceGuard {
        /// 尝试取得单例锁。
        ///
        /// 成功返回 guard；已有实例时返回 [`AcquireError::AlreadyRunning`]，
        /// 调用方应直接退出，不要继续初始化网络。
        pub fn acquire() -> Result<Self, AcquireError> {
            // 互斥量名是固定 ASCII，转成以 NUL 结尾的 UTF-16。
            let mut name: Vec<u16> = MUTEX_NAME.encode_utf16().collect();
            name.push(0);

            // SAFETY: `name` 以 NUL 结尾且在本调用期间有效；安全属性传 NULL
            // 表示使用默认描述符；不要求初始所有权，因此第二个进程拿到的是
            // 同一个内核对象并得到 ERROR_ALREADY_EXISTS。
            let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
            if handle.is_null() {
                // SAFETY: 无参数，只读取当前线程的 LastError。
                return Err(AcquireError::Win32(unsafe { GetLastError() }));
            }

            // SAFETY: 同上，读取本线程最近一次 Win32 错误码。
            if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                // SAFETY: handle 是刚创建成功的有效句柄，关闭一次即可。
                unsafe { CloseHandle(handle) };
                return Err(AcquireError::AlreadyRunning);
            }

            Ok(Self { handle })
        }
    }

    impl Drop for InstanceGuard {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                // SAFETY: handle 由 acquire 创建且只在这里关闭一次。
                unsafe { CloseHandle(self.handle) };
                self.handle = std::ptr::null_mut();
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// 第二个实例必须失败；第一个释放后可以重新取得。
        #[test]
        fn second_instance_is_rejected_until_first_drops() {
            let first = InstanceGuard::acquire().expect("首次获取单例锁");
            assert_eq!(InstanceGuard::acquire().err(), Some(AcquireError::AlreadyRunning));
            drop(first);
            let again = InstanceGuard::acquire().expect("释放后应能重新获取");
            drop(again);
        }
    }
}

#[cfg(windows)]
pub use imp::{AcquireError, InstanceGuard};

#[cfg(not(windows))]
pub use stub::{AcquireError, InstanceGuard};

/// 非 Windows 平台的占位实现：Specter 只面向 Windows，这里仅为
/// 交叉编译单测保留同名 API。
#[cfg(not(windows))]
mod stub {
    /// 占位错误类型。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum AcquireError {
        /// 非 Windows 平台不会出现。
        AlreadyRunning,
        /// 非 Windows 平台不会出现。
        Win32(u32),
    }

    /// 占位 guard。
    pub struct InstanceGuard;

    impl InstanceGuard {
        /// 非 Windows 平台直接返回成功。
        pub fn acquire() -> Result<Self, AcquireError> {
            Ok(Self)
        }
    }
}
