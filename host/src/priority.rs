//! The emulator asks the system to schedule it as the game in front, which it is. The desktop app
//! starts it as a windowless child process, which both systems otherwise read as background work:
//! macOS gives the core's threads the default QoS and lets them drift to efficiency cores, and
//! Windows 11 throttles a process with no window of its own (EcoQoS) onto slow clocks and cores.
//! On an Apple M5 sharing its 4 performance cores with other apps, a frame of GTA Liberty City Stories
//! took about 57 ms at the default QoS, 67 ms at utility and 233 ms at background.

/// Raises this process: its calling thread on macOS (the core's threads inherit it, patches/ps2/0014),
/// the whole process on Windows. Call before the core starts its threads.
pub fn raise() {
    platform::raise();
}

#[cfg(target_os = "macos")]
mod platform {
    /// `QOS_CLASS_USER_INTERACTIVE` (<sys/qos.h>): work the player is waiting on frame by frame.
    const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;

    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
    }

    pub fn raise() {
        // SAFETY: sets the calling thread's own QoS; no pointers.
        let status = unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) };
        if status != 0 {
            eprintln!("rewind-host: could not raise the QoS (error {status}); the console runs at the default");
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::ffi::c_void;

    /// `ProcessPowerThrottling` in `PROCESS_INFORMATION_CLASS`.
    const PROCESS_POWER_THROTTLING: i32 = 4;
    const PROCESS_POWER_THROTTLING_CURRENT_VERSION: u32 = 1;
    /// EcoQoS: slower clocks and efficiency cores for work the system thinks nobody waits on.
    const PROCESS_POWER_THROTTLING_EXECUTION_SPEED: u32 = 0x1;
    /// Windows 11 ignores the timer resolution a throttled process asks for; frame pacing needs it.
    const PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION: u32 = 0x4;
    /// One step above the game window, so the window's own work never starves the console it shows.
    const ABOVE_NORMAL_PRIORITY_CLASS: u32 = 0x8000;

    #[repr(C)]
    struct PowerThrottlingState {
        version: u32,
        control_mask: u32,
        state_mask: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn SetProcessInformation(process: *mut c_void, class: i32, information: *const c_void, size: u32) -> i32;
        fn SetPriorityClass(process: *mut c_void, class: u32) -> i32;
    }

    pub fn raise() {
        // A control bit with its state bit clear opts the process out of that throttling.
        let state = PowerThrottlingState {
            version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            control_mask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            state_mask: 0,
        };
        // SAFETY: the pseudo-handle needs no closing; `state` outlives the call and its size is passed.
        unsafe {
            let process = GetCurrentProcess();
            let size = std::mem::size_of::<PowerThrottlingState>() as u32;
            // Windows 10 before 1709 has no power throttling to opt out of: the call fails there, harmlessly.
            if SetProcessInformation(process, PROCESS_POWER_THROTTLING, (&raw const state).cast(), size) == 0 {
                eprintln!("rewind-host: could not opt out of power throttling");
            }
            if SetPriorityClass(process, ABOVE_NORMAL_PRIORITY_CLASS) == 0 {
                eprintln!("rewind-host: could not raise the priority class");
            }
        }
    }
}

/// Linux schedules a child like its parent, and the browser's build runs in the page's Worker.
#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    pub fn raise() {}
}
