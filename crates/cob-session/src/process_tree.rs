//! Windows ownership for a local PTY's complete process tree.
//!
//! `portable-pty` only exposes a killer for the direct shell process. A Codex
//! or Claude pane normally has deeper descendants (`shell -> node -> agent`),
//! so terminating the shell alone is not enough. Assigning the shell to a
//! kill-on-close Job also covers descendants started after the assignment and
//! cleans them up if CobDeck exits without running Rust destructors.

#[cfg(windows)]
mod windows {
    use std::ffi::c_void;
    use std::io;
    use std::mem;
    use std::ptr;

    use anyhow::{Context as _, Result, ensure};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
    };

    struct JobHandle(HANDLE);

    // The handle is owned by one local session actor and is only closed from
    // that actor's backend.
    unsafe impl Send for JobHandle {}

    impl Drop for JobHandle {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    pub(crate) struct ProcessTree {
        job: JobHandle,
    }

    impl ProcessTree {
        pub(crate) fn attach(pid: u32) -> Result<Self> {
            unsafe {
                let job = CreateJobObjectW(ptr::null(), ptr::null());
                ensure!(
                    !job.is_null(),
                    "CreateJobObjectW failed: {}",
                    io::Error::last_os_error()
                );
                let job = JobHandle(job);

                let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let configured = SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    &limits as *const _ as *const c_void,
                    mem::size_of_val(&limits) as u32,
                );
                ensure!(
                    configured != 0,
                    "SetInformationJobObject failed: {}",
                    io::Error::last_os_error()
                );

                let process = OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA | PROCESS_TERMINATE,
                    0,
                    pid,
                );
                ensure!(
                    !process.is_null(),
                    "OpenProcess({pid}) failed: {}",
                    io::Error::last_os_error()
                );
                let assigned = AssignProcessToJobObject(job.0, process);
                let assign_error = io::Error::last_os_error();
                CloseHandle(process);
                ensure!(
                    assigned != 0,
                    "AssignProcessToJobObject({pid}) failed: {assign_error}"
                );

                Ok::<Self, anyhow::Error>(Self { job })
            }
            .context("failed to create a terminal process job")
        }

        pub(crate) fn terminate(&self) -> io::Result<()> {
            let terminated = unsafe { TerminateJobObject(self.job.0, 1) };
            if terminated == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        }
    }
}

#[cfg(windows)]
pub(crate) use windows::ProcessTree;
