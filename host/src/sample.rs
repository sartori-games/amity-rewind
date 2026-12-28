//! `rewind-host pace --profile <file>` on Windows: where each thread's time goes, by sampling.
//!
//! The cores are MinGW builds, whose symbols no Windows profiler reads. Every `EVERY` a thread of ours stops each
//! other thread for a moment and notes the instruction it was at; the file lists `thread address count`, the
//! address as an offset into the core's library, for `scripts/profile-symbols.sh` to name. Code outside it is counted
//! by its library (`-ntdll.dll`), or as `-generated` when it is in none: what a recompiler made. After a library
//! comes the core's function that called it (`-msvcrt.dll:4f2a0`), as the stack's nearest address in the core says.

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Long enough that stopping every thread costs a few percent, short enough for thousands of samples in seconds.
const EVERY: Duration = Duration::from_millis(1);

const TH32CS_SNAPTHREAD: u32 = 0x4;
/// `THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION`.
const THREAD_ACCESS: u32 = 0x2 | 0x8 | 0x40;
/// `CONTEXT_AMD64 | CONTEXT_CONTROL`: the instruction pointer and little else.
const CONTEXT_RSP_AT: usize = 0x98;
/// How far up the stack the caller is looked for, in words: past a library function's saved registers, not into
/// frames of long ago.
const CALLER_WORDS: usize = 96;
const CONTEXT_CONTROL: u32 = 0x10_0001;
/// `CONTEXT` of winnt.h for x86-64: its size, and where its flags and instruction pointer are.
const CONTEXT_BYTES: usize = 1232;
const CONTEXT_FLAGS_AT: usize = 0x30;
const CONTEXT_RIP_AT: usize = 0xf8;

#[repr(C)]
struct ThreadEntry {
    size: u32,
    usage: u32,
    thread: u32,
    process: u32,
    base_priority: i32,
    delta_priority: i32,
    flags: u32,
}

/// The most libraries looked at: a process with a GPU driver loaded has about a hundred.
const MODULES_MAX: usize = 512;

/// Where a sample was: at an offset in the core's library, in the library of `modules` at an index, or in none.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Place {
    Core(u64),
    Module { index: usize, caller: Option<u64> },
    Generated,
}

struct Module {
    base: u64,
    size: u64,
    name: String,
}

/// The libraries this process has loaded.
fn modules() -> Vec<Module> {
    let mut handles = [std::ptr::null_mut(); MODULES_MAX];
    let mut needed = 0;
    // SAFETY: this process's own modules, each buffer passed with its size.
    unsafe {
        let process = GetCurrentProcess();
        K32EnumProcessModules(process, handles.as_mut_ptr(), std::mem::size_of_val(&handles) as u32, &mut needed);
        let count = (needed as usize / std::mem::size_of::<*mut c_void>()).min(MODULES_MAX);
        handles[..count]
            .iter()
            .map(|&handle| {
                let mut info = ModuleInfo::default();
                K32GetModuleInformation(process, handle, &mut info, std::mem::size_of::<ModuleInfo>() as u32);
                let mut name = [0u8; 128];
                let len = K32GetModuleBaseNameA(process, handle, name.as_mut_ptr(), name.len() as u32);
                Module { base: info.base as u64, size: u64::from(info.size), name: String::from_utf8_lossy(&name[..len as usize]).into_owned() }
            })
            .collect()
    }
}

#[repr(C)]
#[derive(Default)]
struct ModuleInfo {
    base: usize,
    size: u32,
    entry: usize,
}

/// `MEMORY_BASIC_INFORMATION`.
#[repr(C)]
#[derive(Default)]
struct Region {
    base: usize,
    allocation: usize,
    allocation_protect: u32,
    partition: u16,
    size: usize,
    state: u32,
    protect: u32,
    kind: u32,
}

#[repr(C, align(16))]
struct Context([u8; CONTEXT_BYTES]);

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn GetCurrentProcessId() -> u32;
    fn GetCurrentThreadId() -> u32;
    fn CreateToolhelp32Snapshot(flags: u32, process: u32) -> *mut c_void;
    fn Thread32First(snapshot: *mut c_void, entry: *mut ThreadEntry) -> i32;
    fn Thread32Next(snapshot: *mut c_void, entry: *mut ThreadEntry) -> i32;
    fn OpenThread(access: u32, inherit: i32, thread: u32) -> *mut c_void;
    fn SuspendThread(thread: *mut c_void) -> u32;
    fn ResumeThread(thread: *mut c_void) -> u32;
    fn GetThreadContext(thread: *mut c_void, context: *mut Context) -> i32;
    fn GetThreadTimes(thread: *mut c_void, created: *mut u64, exited: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
    fn VirtualQuery(address: *const c_void, region: *mut Region, size: usize) -> usize;
    fn CloseHandle(handle: *mut c_void) -> i32;
    fn K32EnumProcessModules(process: *mut c_void, modules: *mut *mut c_void, bytes: u32, needed: *mut u32) -> i32;
    fn K32GetModuleBaseNameA(process: *mut c_void, module: *mut c_void, name: *mut u8, size: u32) -> u32;
    fn K32GetModuleInformation(process: *mut c_void, module: *mut c_void, info: *mut ModuleInfo, size: u32) -> i32;
}

/// Processor time `thread` has used, in 100 ns; a sample only counts while this moves, so waiting costs nothing.
unsafe fn busy(thread: *mut c_void) -> u64 {
    let (mut created, mut exited, mut kernel, mut user) = (0, 0, 0, 0);
    // SAFETY: a live handle and four places to write.
    unsafe { GetThreadTimes(thread, &mut created, &mut exited, &mut kernel, &mut user) };
    kernel + user
}

pub struct Sampler {
    stop: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<HashMap<(u32, Place), u64>>,
    modules: Arc<Vec<Module>>,
}

impl Sampler {
    /// Starts sampling the threads there are now; `library` is the core's file name.
    pub fn start(library: &str) -> Sampler {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let modules = Arc::new(modules());
        let known = Arc::clone(&modules);
        let core = modules.iter().position(|m| m.name.eq_ignore_ascii_case(library));
        let thread = std::thread::spawn(move || sample(&known, core, &stopped));
        Sampler { stop, thread, modules }
    }

    pub fn finish(self, into: &Path) -> std::io::Result<()> {
        self.stop.store(true, Ordering::Relaxed);
        let counts = self.thread.join().unwrap_or_default();
        let mut lines: Vec<_> = counts.into_iter().collect();
        lines.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        let text: String = lines
            .into_iter()
            .map(|((thread, place), n)| match place {
                Place::Core(at) => format!("{thread} {at:x} {n}\n"),
                Place::Module { index, caller: None } => format!("{thread} -{} {n}\n", self.modules[index].name),
                Place::Module { index, caller: Some(at) } => format!("{thread} -{}:{at:x} {n}\n", self.modules[index].name),
                Place::Generated => format!("{thread} -generated {n}\n"),
            })
            .collect();
        std::fs::write(into, text)
    }
}

fn word(context: &Context, at: usize) -> u64 {
    context.0[at..at + 8].iter().rev().fold(0, |v, b| v << 8 | u64::from(*b))
}

fn sample(modules: &[Module], core: Option<usize>, stop: &AtomicBool) -> HashMap<(u32, Place), u64> {
    let mut counts = HashMap::new();
    // SAFETY: Toolhelp and thread calls as documented, on this process's own threads and never on this one; a
    // suspended thread is resumed before anything here allocates, since it may hold the allocator's lock.
    unsafe {
        let mut threads = Vec::new();
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        let mut entry = ThreadEntry { size: std::mem::size_of::<ThreadEntry>() as u32, usage: 0, thread: 0, process: 0, base_priority: 0, delta_priority: 0, flags: 0 };
        let mut more = Thread32First(snapshot, &mut entry);
        while more != 0 {
            if entry.process == GetCurrentProcessId() && entry.thread != GetCurrentThreadId() {
                let handle = OpenThread(THREAD_ACCESS, 0, entry.thread);
                if !handle.is_null() {
                    threads.push((entry.thread, handle, busy(handle)));
                }
            }
            more = Thread32Next(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
        let mut context = Box::new(Context([0; CONTEXT_BYTES]));
        while !stop.load(Ordering::Relaxed) {
            for (id, handle, _) in &threads {
                context.0[CONTEXT_FLAGS_AT..CONTEXT_FLAGS_AT + 4].copy_from_slice(&CONTEXT_CONTROL.to_le_bytes());
                if SuspendThread(*handle) == u32::MAX {
                    continue;
                }
                let got = GetThreadContext(*handle, &mut *context);
                let mut stack = [0u64; CALLER_WORDS];
                if got != 0 {
                    // A stack in use is one committed region from its pointer up to its base.
                    let top = word(&context, CONTEXT_RSP_AT);
                    let mut region = Region::default();
                    VirtualQuery(top as *const c_void, &mut region, std::mem::size_of::<Region>());
                    let words = ((region.base + region.size) as u64).saturating_sub(top) as usize / 8;
                    std::ptr::copy_nonoverlapping(top as *const u64, stack.as_mut_ptr(), words.min(CALLER_WORDS));
                }
                ResumeThread(*handle);
                if got == 0 {
                    continue;
                }
                let rip = word(&context, CONTEXT_RIP_AT);
                let place = match modules.iter().position(|m| rip >= m.base && rip < m.base + m.size) {
                    Some(i) if Some(i) == core => Place::Core(rip - modules[i].base),
                    Some(index) => Place::Module { index, caller: core.and_then(|c| stack.iter().find_map(|at| at.checked_sub(modules[c].base).filter(|at| *at < modules[c].size))) },
                    None => Place::Generated,
                };
                *counts.entry((*id, place)).or_insert(0) += 1;
            }
            std::thread::sleep(EVERY);
        }
        for (id, handle, before) in threads {
            eprintln!("thread {id}: {:.2} s of processor time", (busy(handle) - before) as f64 / 1e7);
            CloseHandle(handle);
        }
    }
    counts
}
