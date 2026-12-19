//! The Job Object a sandboxed command runs in: everything it starts ends with it, and it cannot
//! reach the user's windows, clipboard or sign-out through it.

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_UILIMIT_DESKTOP,
    JOB_OBJECT_UILIMIT_DISPLAYSETTINGS, JOB_OBJECT_UILIMIT_EXITWINDOWS, JOB_OBJECT_UILIMIT_GLOBALATOMS,
    JOB_OBJECT_UILIMIT_HANDLES, JOB_OBJECT_UILIMIT_READCLIPBOARD, JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS,
    JOB_OBJECT_UILIMIT_WRITECLIPBOARD, JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicUIRestrictions, JobObjectExtendedLimitInformation, SetInformationJobObject,
};

use super::sys::{Handle, Res, last};

pub struct Job(Handle);

impl Job {
    /// A job that ends what is in it when the last handle to it closes; `windows` also keeps its
    /// processes from the user's windows.
    pub fn new(windows: bool) -> Res<Job> {
        // SAFETY: plain calls with structures of the sizes given.
        unsafe {
            let job = Handle::new(CreateJobObjectW(std::ptr::null(), std::ptr::null()))
                .ok_or_else(|| last("A job for the command cannot be made"))?;
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let size = std::mem::size_of_val(&limits) as u32;
            let p = std::ptr::from_ref(&limits).cast();
            if SetInformationJobObject(job.0, JobObjectExtendedLimitInformation, p, size) == 0 {
                return Err(last("The command's job cannot be limited"));
            }
            if windows {
                let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
                    UIRestrictionsClass: JOB_OBJECT_UILIMIT_DESKTOP
                        | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
                        | JOB_OBJECT_UILIMIT_EXITWINDOWS
                        | JOB_OBJECT_UILIMIT_GLOBALATOMS
                        | JOB_OBJECT_UILIMIT_HANDLES
                        | JOB_OBJECT_UILIMIT_READCLIPBOARD
                        | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS
                        | JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
                };
                let size = std::mem::size_of_val(&ui) as u32;
                let p = std::ptr::from_ref(&ui).cast();
                if SetInformationJobObject(job.0, JobObjectBasicUIRestrictions, p, size) == 0 {
                    return Err(last("The command's job cannot be limited"));
                }
            }
            Ok(Job(job))
        }
    }

    pub fn take(&self, process: HANDLE) -> Res<()> {
        // SAFETY: both handles are open.
        if unsafe { AssignProcessToJobObject(self.0.0, process) } == 0 {
            return Err(last("The command cannot be put in its job"));
        }
        Ok(())
    }
}
