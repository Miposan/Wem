//! Daemon 子进程生命周期管理。
//!
//! Windows 子进程不会自动随 daemon 退出。这里把 daemon 放入一个
//! `KILL_ON_JOB_CLOSE` Job Object：daemon 正常退出或被强杀时，内核关闭 Job
//! 句柄，由 daemon 派生的 shell / hook / MCP 进程会被一起清理。

#[cfg(target_os = "windows")]
pub(crate) fn install() {
    use std::{ptr, sync::OnceLock};

    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    // HANDLE 是指针，不适合放进全局静态量；保存为 usize 只用于标记初始化状态。
    #[derive(Clone, Copy)]
    struct JobHandle(usize);

    static JOB: OnceLock<JobHandle> = OnceLock::new();
    if JOB.get().is_some_and(|job| job.0 != 0) {
        return;
    }

    // SAFETY: 参数均为空指针/常量；返回句柄只传给同一批 Win32 API。
    unsafe {
        let job = CreateJobObjectW(ptr::null(), ptr::null());
        if job.is_null() {
            tracing::warn!("无法创建 Windows Job Object，daemon 异常退出后子进程可能残留");
            return;
        }

        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let configured = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const core::ffi::c_void,
            core::mem::size_of_val(&info) as u32,
        );
        if configured == 0 {
            tracing::warn!("Windows Job Object 配置失败，daemon 异常退出后子进程可能残留");
            CloseHandle(job);
            return;
        }

        let current = GetCurrentProcess();
        if AssignProcessToJobObject(job, current) == 0 {
            tracing::warn!("daemon 加入 Windows Job Object 失败，子进程生命周期无法随 daemon 清理");
            CloseHandle(job);
            return;
        }

        if JOB.set(JobHandle(job as usize)).is_err() {
            tracing::warn!("Windows Job Object 重复初始化，忽略后续实例");
        }
        tracing::info!("Windows Job Object 已启用，daemon 退出时会清理派生进程");
    }
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn install() {
    // Unix 侧继续沿用进程组与 kill_on_drop 语义。
}
