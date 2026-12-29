//! The GPU a core draws with, and the way its pictures come back (libretro_vulkan.h, interface version 5).
//!
//! The helper has no window of its own: it makes a Vulkan device the way the core asks (its negotiation interface),
//! and copies each picture the core hands over into memory the CPU reads, to send to the game window. The copy runs
//! on the GPU after the core's own work, in a ring of `SLOTS`: a picture is collected once its fence signals, while
//! the console goes on with the next frame.
//!
//! Threads: the core calls `lock_queue` and `unlock_queue` from any thread; everything else happens on the thread
//! that runs the core.

use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_uint, c_void};
use std::process::{Command, Stdio};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use ash::vk;
use ash::vk::Handle;

use crate::core::PixelFormat;

/// Pictures in flight between the core and the window. The core also gets this as its number of sync indices: it
/// keeps an image untouched until its slot comes round again.
const SLOTS: usize = 3;
/// How long a picture may take on the GPU before the device counts as lost: no frame of a console takes seconds.
const FENCE_TIMEOUT_NS: u64 = 5_000_000_000;

const INTERFACE_VULKAN: c_uint = 0;
const INTERFACE_VERSION: c_uint = 5;
/// `RETRO_HW_RENDER_CONTEXT_NEGOTIATION_INTERFACE_VULKAN_VERSION`: 2 lets the core make the instance too.
pub const NEGOTIATION_VERSION: c_uint = 2;

/// `retro_vulkan_image`.
#[repr(C)]
struct CoreImage {
    view: vk::ImageView,
    layout: vk::ImageLayout,
    create_info: vk::ImageViewCreateInfo<'static>,
}

/// `retro_vulkan_context`: what the core's device creation fills in.
#[repr(C)]
#[derive(Default)]
struct DeviceContext {
    gpu: vk::PhysicalDevice,
    device: vk::Device,
    queue: vk::Queue,
    queue_family: u32,
    present_queue: vk::Queue,
    present_family: u32,
}

type CreateInstanceWrapper = unsafe extern "C" fn(*mut c_void, *const vk::InstanceCreateInfo<'_>) -> vk::Instance;
type CreateDeviceWrapper = unsafe extern "C" fn(vk::PhysicalDevice, *mut c_void, *const vk::DeviceCreateInfo<'_>) -> vk::Device;

/// `retro_hw_render_context_negotiation_interface_vulkan`. The fields from `create_instance` on exist from version 2.
#[repr(C)]
pub struct Negotiation {
    kind: c_uint,
    version: c_uint,
    application_info: Option<unsafe extern "C" fn() -> *const vk::ApplicationInfo<'static>>,
    create_device: Option<
        unsafe extern "C" fn(
            *mut DeviceContext,
            vk::Instance,
            vk::PhysicalDevice,
            vk::SurfaceKHR,
            vk::PFN_vkGetInstanceProcAddr,
            *const *const c_char,
            c_uint,
            *const *const c_char,
            c_uint,
            *const vk::PhysicalDeviceFeatures,
        ) -> bool,
    >,
    destroy_device: Option<unsafe extern "C" fn()>,
    create_instance: Option<unsafe extern "C" fn(vk::PFN_vkGetInstanceProcAddr, *const vk::ApplicationInfo<'static>, CreateInstanceWrapper, *mut c_void) -> vk::Instance>,
    create_device2: Option<
        unsafe extern "C" fn(*mut DeviceContext, vk::Instance, vk::PhysicalDevice, vk::SurfaceKHR, vk::PFN_vkGetInstanceProcAddr, CreateDeviceWrapper, *mut c_void) -> bool,
    >,
}

/// `retro_hw_render_interface_vulkan`.
#[repr(C)]
struct Interface {
    kind: c_uint,
    version: c_uint,
    handle: *mut c_void,
    instance: vk::Instance,
    gpu: vk::PhysicalDevice,
    device: vk::Device,
    get_device_proc_addr: vk::PFN_vkGetDeviceProcAddr,
    get_instance_proc_addr: vk::PFN_vkGetInstanceProcAddr,
    queue: vk::Queue,
    queue_family: c_uint,
    set_image: unsafe extern "C" fn(*mut c_void, *const CoreImage, u32, *const vk::Semaphore, u32),
    get_sync_index: unsafe extern "C" fn(*mut c_void) -> u32,
    get_sync_index_mask: unsafe extern "C" fn(*mut c_void) -> u32,
    set_command_buffers: unsafe extern "C" fn(*mut c_void, u32, *const vk::CommandBuffer),
    wait_sync_index: unsafe extern "C" fn(*mut c_void),
    lock_queue: unsafe extern "C" fn(*mut c_void),
    unlock_queue: unsafe extern "C" fn(*mut c_void),
    set_signal_semaphore: unsafe extern "C" fn(*mut c_void, vk::Semaphore),
}

/// Who may submit to the queue: the core's threads and this one take turns.
#[derive(Default)]
struct QueueLock {
    taken: Mutex<bool>,
    freed: Condvar,
}

impl QueueLock {
    fn lock(&self) {
        let mut taken = self.taken.lock().unwrap_or_else(|e| e.into_inner());
        while *taken {
            taken = self.freed.wait(taken).unwrap_or_else(|e| e.into_inner());
        }
        *taken = true;
    }

    fn unlock(&self) {
        *self.taken.lock().unwrap_or_else(|e| e.into_inner()) = false;
        self.freed.notify_one();
    }
}

/// The image the core handed over last, as the copy needs it.
#[derive(Clone, Copy)]
struct Handed {
    image: vk::Image,
    layout: vk::ImageLayout,
    format: PixelFormat,
    mip: u32,
    layer: u32,
}

/// One picture's way back: the copy's commands, its fence and the memory it lands in, mapped for the CPU.
struct Slot {
    commands: vk::CommandBuffer,
    done: vk::Fence,
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    mapped: *const u8,
    capacity: usize,
    /// The picture in it; none once collected.
    picture: Option<(u32, u32, PixelFormat)>,
}

struct Ring {
    slots: Vec<Slot>,
    /// The slot the next picture goes into: the core's sync index.
    next: usize,
}

/// What the core reaches through the interface's `handle`; it never moves while the core is open.
struct Shared {
    device: ash::Device,
    memory: vk::PhysicalDeviceMemoryProperties,
    queue: vk::Queue,
    pool: vk::CommandPool,
    lock: QueueLock,
    handed: Cell<Option<Handed>>,
    ring: RefCell<Ring>,
    /// A device that failed once draws nothing more; the session goes on without pictures until it restarts.
    lost: Cell<bool>,
}

pub struct Gpu {
    shared: Box<Shared>,
    interface: Box<Interface>,
    instance: ash::Instance,
    destroy_device: Option<unsafe extern "C" fn()>,
    /// Kept last: everything above calls into the loader it holds open.
    _entry: ash::Entry,
}

/// The file that gives a Mac Vulkan over Metal, next to this binary (scripts/moltenvk.sh; the desktop app takes only
/// lowercase names).
#[cfg(target_os = "macos")]
const MOLTENVK: &str = "libmoltenvk.dylib";

/// This computer's Vulkan: the system's loader, or on a Mac, which has none of its own, the MoltenVK shipped with us.
/// A Mac whose player installed another loader still gets ours, the one tried with these cores.
fn load_vulkan() -> Result<ash::Entry, ash::LoadingError> {
    #[cfg(target_os = "macos")]
    if let Ok(exe) = std::env::current_exe() {
        // SAFETY: loading Vulkan runs its initialiser and nothing of ours.
        let ours = unsafe { ash::Entry::load_from(exe.with_file_name(MOLTENVK)) };
        if ours.is_ok() {
            return ours;
        }
    }
    // SAFETY: as above.
    unsafe { ash::Entry::load() }
}

/// How long a driver may take to name its GPU before the console starts without it.
const ASK_WAIT: Duration = Duration::from_secs(5);
/// How often the asking process is looked at.
const ASK_POLL: Duration = Duration::from_millis(5);

/// winbase.h.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// `adapter_name`, asked by another process of this program (`rewind-host gpu`): a driver that crashes or hangs, as
/// MoltenVK does on a Mac without Metal, takes that one with it, and the console draws on the processor.
pub fn ask_adapter_name() -> Option<String> {
    let mut command = Command::new(std::env::current_exe().ok()?);
    command.arg("gpu").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    // Without it Windows opens a console window over the game for as long as the question takes.
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
    let mut asking = command.spawn().inspect_err(|e| eprintln!("asking for the GPU: {e}")).ok()?;
    let deadline = Instant::now() + ASK_WAIT;
    while asking.try_wait().ok()?.is_none() {
        if Instant::now() > deadline {
            eprintln!("the GPU's driver doesn't answer: the processor draws");
            // Already gone is as good as killed.
            let _ = asking.kill();
            break;
        }
        std::thread::sleep(ASK_POLL);
    }
    let answer = asking.wait_with_output().ok()?;
    if !answer.status.success() {
        eprintln!("no GPU to draw on ({}): the processor draws", answer.status);
        return None;
    }
    Some(String::from_utf8_lossy(&answer.stdout).trim().to_owned()).filter(|name| !name.is_empty())
}

/// What this computer's best GPU is called; none when no Vulkan driver runs on one.
pub fn adapter_name() -> Option<String> {
    let entry = load_vulkan().ok()?;
    let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_1);
    let info = vk::InstanceCreateInfo::default().application_info(&app);
    // SAFETY: the structs outlive the calls, and the instance is destroyed before the loader closes.
    unsafe {
        let instance = entry.create_instance(&info, None).ok()?;
        let name = instance.enumerate_physical_devices().ok().and_then(|gpus| {
            gpus.into_iter()
                .map(|gpu| instance.get_physical_device_properties(gpu))
                .filter(|p| p.api_version >= vk::API_VERSION_1_1)
                .max_by_key(|p| match p.device_type {
                    vk::PhysicalDeviceType::DISCRETE_GPU => 3,
                    vk::PhysicalDeviceType::INTEGRATED_GPU => 2,
                    vk::PhysicalDeviceType::VIRTUAL_GPU => 1,
                    _ => 0,
                })
                // A driver that rasterizes on the CPU is slower than the core's own software renderer.
                .filter(|p| p.device_type != vk::PhysicalDeviceType::CPU)
                .and_then(|p| p.device_name_as_c_str().ok().map(|n| n.to_string_lossy().into_owned()))
        });
        instance.destroy_instance(None);
        name
    }
}

unsafe extern "C" fn create_instance(opaque: *mut c_void, info: *const vk::InstanceCreateInfo<'_>) -> vk::Instance {
    // SAFETY: `opaque` is the entry `open` passed, alive for the whole negotiation; `info` is the core's.
    unsafe {
        let entry = &*opaque.cast::<ash::Entry>();
        let mut instance = vk::Instance::null();
        let made = (entry.fp_v1_0().create_instance)(info, std::ptr::null(), &mut instance);
        if made == vk::Result::SUCCESS { instance } else { vk::Instance::null() }
    }
}

unsafe extern "C" fn create_device(gpu: vk::PhysicalDevice, opaque: *mut c_void, info: *const vk::DeviceCreateInfo<'_>) -> vk::Device {
    // SAFETY: `opaque` is the instance `open` passed, alive for the whole negotiation; `info` is the core's.
    unsafe {
        let instance = &*opaque.cast::<ash::Instance>();
        let mut device = vk::Device::null();
        let made = (instance.fp_v1_0().create_device)(gpu, info, std::ptr::null(), &mut device);
        if made == vk::Result::SUCCESS { device } else { vk::Device::null() }
    }
}

impl Gpu {
    /// Makes the instance and the device as the core's `negotiation` asks, ready for its `context_reset`.
    pub fn open(negotiation: &Negotiation) -> Result<Gpu, String> {
        let entry = load_vulkan().map_err(|e| format!("Vulkan: {e}"))?;
        let get_instance_proc_addr = entry.static_fn().get_instance_proc_addr;
        // SAFETY: the calls below follow libretro_vulkan.h: version 2's functions are only read from a version 2
        // interface, the wrappers' opaque pointers outlive the calls they are passed to, and every handle is checked.
        unsafe {
            let app = negotiation.application_info.map_or(std::ptr::null(), |f| f());
            let v2 = negotiation.version >= NEGOTIATION_VERSION;
            let raw_instance = match negotiation.create_instance.filter(|_| v2) {
                Some(make) => make(get_instance_proc_addr, app, create_instance, (&raw const entry).cast_mut().cast()),
                None => {
                    let info = vk::InstanceCreateInfo { p_application_info: app, ..Default::default() };
                    create_instance((&raw const entry).cast_mut().cast(), &info)
                }
            };
            if raw_instance.is_null() {
                return Err("Vulkan: no instance".into());
            }
            let instance = ash::Instance::load(entry.static_fn(), raw_instance);
            let mut context = DeviceContext::default();
            let made = if let Some(make) = negotiation.create_device2.filter(|_| v2) {
                let opaque = (&raw const instance).cast_mut().cast();
                make(&mut context, raw_instance, vk::PhysicalDevice::null(), vk::SurfaceKHR::null(), get_instance_proc_addr, create_device, opaque)
            } else if let Some(make) = negotiation.create_device {
                let features = vk::PhysicalDeviceFeatures::default();
                let none = std::ptr::null();
                make(&mut context, raw_instance, vk::PhysicalDevice::null(), vk::SurfaceKHR::null(), get_instance_proc_addr, none, 0, none, 0, &features)
            } else {
                false
            };
            if !made || context.device.is_null() || context.queue.is_null() {
                instance.destroy_instance(None);
                return Err("Vulkan: this GPU can't run the renderer".into());
            }
            let device = ash::Device::load(instance.fp_v1_0(), context.device);
            let shared = match Shared::new(&instance, device.clone(), &context) {
                Ok(shared) => Box::new(shared),
                Err(e) => {
                    device.destroy_device(None);
                    instance.destroy_instance(None);
                    return Err(format!("Vulkan: {e}"));
                }
            };
            let interface = Box::new(Interface {
                kind: INTERFACE_VULKAN,
                version: INTERFACE_VERSION,
                handle: (&raw const *shared).cast_mut().cast(),
                instance: raw_instance,
                gpu: context.gpu,
                device: context.device,
                get_device_proc_addr: instance.fp_v1_0().get_device_proc_addr,
                get_instance_proc_addr,
                queue: context.queue,
                queue_family: context.queue_family,
                set_image,
                get_sync_index,
                get_sync_index_mask,
                set_command_buffers,
                wait_sync_index,
                lock_queue,
                unlock_queue,
                set_signal_semaphore,
            });
            Ok(Gpu { shared, interface, instance, destroy_device: negotiation.destroy_device, _entry: entry })
        }
    }

    /// What `GET_HW_RENDER_INTERFACE` answers; it lives as long as this does.
    pub fn interface(&self) -> *const c_void {
        (&raw const *self.interface).cast()
    }

    /// Sends the core's last image on its way back; a no-op when the core cleared it (a blank screen).
    pub fn capture(&self, width: u32, height: u32) {
        let Some(handed) = self.shared.handed.get() else { return };
        if self.shared.lost.get() || width == 0 || height == 0 {
            return;
        }
        if let Err(e) = self.shared.copy(handed, width, height) {
            eprintln!("rewind-host: the GPU stopped answering: {e}");
            self.shared.lost.set(true);
        }
    }

    /// It stopped answering: `capture` brings nothing back any more.
    pub fn lost(&self) -> bool {
        self.shared.lost.get()
    }

    /// Hands `f` the oldest picture that is back, once; with `wait`, waits for one still on its way. False when
    /// there is none.
    pub fn collect(&self, wait: bool, f: impl FnOnce(u32, u32, PixelFormat, &[u8])) -> bool {
        self.shared.collect(wait, f)
    }
}

impl Gpu {
    /// Whether a picture is still on its way.
    pub fn pending(&self) -> bool {
        self.shared.ring.borrow().slots.iter().any(|s| s.picture.is_some())
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        // SAFETY: the core is done with its context (`Core::drop` calls `context_destroy` first); the device is idle
        // before anything on it is destroyed, and nothing here is used after.
        unsafe {
            let shared = &self.shared;
            let _ = shared.device.device_wait_idle();
            for slot in &shared.ring.borrow().slots {
                shared.device.destroy_fence(slot.done, None);
                shared.device.destroy_buffer(slot.buffer, None);
                shared.device.free_memory(slot.memory, None);
            }
            shared.device.destroy_command_pool(shared.pool, None);
            if let Some(destroy) = self.destroy_device {
                destroy();
            }
            shared.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

/// The picture format a Vulkan image's bytes already are; none for one the window can't draw.
fn pixel_format(format: vk::Format) -> Option<PixelFormat> {
    match format {
        vk::Format::R8G8B8A8_UNORM | vk::Format::R8G8B8A8_SRGB => Some(PixelFormat::Rgba8888),
        vk::Format::B8G8R8A8_UNORM | vk::Format::B8G8R8A8_SRGB => Some(PixelFormat::Xrgb8888),
        _ => None,
    }
}

impl Shared {
    unsafe fn new(instance: &ash::Instance, device: ash::Device, context: &DeviceContext) -> Result<Shared, vk::Result> {
        // SAFETY: `device` was just made on `context.gpu`, and what is made here is destroyed in `Gpu::drop`.
        unsafe {
            let pool_info = vk::CommandPoolCreateInfo::default()
                .queue_family_index(context.queue_family)
                .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
            let pool = device.create_command_pool(&pool_info, None)?;
            let buffers = vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(SLOTS as u32);
            let mut slots = Vec::with_capacity(SLOTS);
            for commands in device.allocate_command_buffers(&buffers)? {
                slots.push(Slot {
                    commands,
                    // Signalled: a slot never used has nothing to wait for.
                    done: device.create_fence(&vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED), None)?,
                    buffer: vk::Buffer::null(),
                    memory: vk::DeviceMemory::null(),
                    mapped: std::ptr::null(),
                    capacity: 0,
                    picture: None,
                });
            }
            Ok(Shared {
                memory: instance.get_physical_device_memory_properties(context.gpu),
                queue: context.queue,
                device,
                pool,
                lock: QueueLock::default(),
                handed: Cell::new(None),
                ring: RefCell::new(Ring { slots, next: 0 }),
                lost: Cell::new(false),
            })
        }
    }

    /// Memory the CPU reads fast: cached where the driver has it, since reading the write-combined kind back is
    /// several times slower than the copy itself.
    fn readback_memory(&self, allowed: u32) -> Option<u32> {
        let coherent = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        [coherent | vk::MemoryPropertyFlags::HOST_CACHED, coherent].into_iter().find_map(|wanted| {
            self.memory.memory_types_as_slice().iter().enumerate()
                .position(|(i, t)| allowed & (1 << i) != 0 && t.property_flags.contains(wanted))
                .map(|i| i as u32)
        })
    }

    /// Gives `slot` room for `bytes`; its fence has signalled, so the GPU is done with the old buffer.
    unsafe fn grow(&self, slot: &mut Slot, bytes: usize) -> Result<(), vk::Result> {
        if slot.capacity >= bytes {
            return Ok(());
        }
        // SAFETY: the old buffer is idle; the new one is bound to memory of its own size before it is mapped.
        unsafe {
            self.device.destroy_buffer(slot.buffer, None);
            self.device.free_memory(slot.memory, None);
            (slot.buffer, slot.memory, slot.mapped, slot.capacity) = (vk::Buffer::null(), vk::DeviceMemory::null(), std::ptr::null(), 0);
            let info = vk::BufferCreateInfo::default().size(bytes as u64).usage(vk::BufferUsageFlags::TRANSFER_DST);
            slot.buffer = self.device.create_buffer(&info, None)?;
            let needs = self.device.get_buffer_memory_requirements(slot.buffer);
            let kind = self.readback_memory(needs.memory_type_bits).ok_or(vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
            let memory = vk::MemoryAllocateInfo::default().allocation_size(needs.size).memory_type_index(kind);
            slot.memory = self.device.allocate_memory(&memory, None)?;
            self.device.bind_buffer_memory(slot.buffer, slot.memory, 0)?;
            slot.mapped = self.device.map_memory(slot.memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())?.cast();
            slot.capacity = bytes;
        }
        Ok(())
    }

    fn copy(&self, handed: Handed, width: u32, height: u32) -> Result<(), vk::Result> {
        let mut ring = self.ring.borrow_mut();
        let next = ring.next;
        let slot = &mut ring.slots[next];
        let bytes = width as usize * height as usize * handed.format.bytes_per_pixel();
        // SAFETY: the slot's fence has signalled before its commands and buffer are reused; the image belongs to the
        // core, which keeps it as it is until this slot's fence signals again (wait_sync_index).
        unsafe {
            self.device.wait_for_fences(&[slot.done], true, FENCE_TIMEOUT_NS)?;
            self.grow(slot, bytes)?;
            self.device.begin_command_buffer(slot.commands, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))?;
            // GENERAL is an image the core may be reading too: it stays in that layout.
            let copied_in = if handed.layout == vk::ImageLayout::GENERAL { vk::ImageLayout::GENERAL } else { vk::ImageLayout::TRANSFER_SRC_OPTIMAL };
            let range = vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: handed.mip,
                level_count: 1,
                base_array_layer: handed.layer,
                layer_count: 1,
            };
            let barrier = |from, to, before, after| {
                vk::ImageMemoryBarrier::default()
                    .old_layout(from)
                    .new_layout(to)
                    .src_access_mask(before)
                    .dst_access_mask(after)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(handed.image)
                    .subresource_range(range)
            };
            let all = vk::PipelineStageFlags::ALL_COMMANDS;
            let transfer = vk::PipelineStageFlags::TRANSFER;
            let none = vk::DependencyFlags::empty();
            let into = barrier(handed.layout, copied_in, vk::AccessFlags::MEMORY_WRITE, vk::AccessFlags::TRANSFER_READ);
            self.device.cmd_pipeline_barrier(slot.commands, all, transfer, none, &[], &[], &[into]);
            let region = vk::BufferImageCopy::default()
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: handed.mip,
                    base_array_layer: handed.layer,
                    layer_count: 1,
                })
                .image_extent(vk::Extent3D { width, height, depth: 1 });
            self.device.cmd_copy_image_to_buffer(slot.commands, handed.image, copied_in, slot.buffer, &[region]);
            let back = barrier(copied_in, handed.layout, vk::AccessFlags::TRANSFER_READ, vk::AccessFlags::MEMORY_READ);
            self.device.cmd_pipeline_barrier(slot.commands, transfer, all, none, &[], &[], &[back]);
            let to_cpu = vk::BufferMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::HOST_READ)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .buffer(slot.buffer)
                .size(vk::WHOLE_SIZE);
            self.device.cmd_pipeline_barrier(slot.commands, transfer, vk::PipelineStageFlags::HOST, none, &[], &[to_cpu], &[]);
            self.device.end_command_buffer(slot.commands)?;
            self.device.reset_fences(&[slot.done])?;
            let commands = [slot.commands];
            let submit = [vk::SubmitInfo::default().command_buffers(&commands)];
            self.lock.lock();
            let submitted = self.device.queue_submit(self.queue, &submit, slot.done);
            self.lock.unlock();
            submitted?;
        }
        slot.picture = Some((width, height, handed.format));
        ring.next = (next + 1) % SLOTS;
        Ok(())
    }

    fn collect(&self, wait: bool, f: impl FnOnce(u32, u32, PixelFormat, &[u8])) -> bool {
        let mut ring = self.ring.borrow_mut();
        let next = ring.next;
        // From `next` round to it again is oldest to newest.
        let Some(at) = (0..SLOTS).map(|i| (next + i) % SLOTS).find(|&i| ring.slots[i].picture.is_some()) else { return false };
        let slot = &mut ring.slots[at];
        // SAFETY: the fence is the slot's; once it signals, the GPU has written the buffer and won't touch it again
        // until `copy` reuses the slot, which needs `ring`.
        unsafe {
            let back = if wait {
                self.device.wait_for_fences(&[slot.done], true, FENCE_TIMEOUT_NS).is_ok()
            } else {
                self.device.get_fence_status(slot.done).unwrap_or(false)
            };
            if !back {
                return false;
            }
            let Some((width, height, format)) = slot.picture.take() else { return false };
            let bytes = width as usize * height as usize * format.bytes_per_pixel();
            f(width, height, format, std::slice::from_raw_parts(slot.mapped, bytes));
        }
        true
    }

    /// Waits until the slot the next picture goes into is free: the core may then reuse what it handed over there.
    fn wait_next(&self) {
        let ring = self.ring.borrow();
        // SAFETY: a fence of this device; a timeout surfaces in the next `copy`, which waits on it too.
        let _ = unsafe { self.device.wait_for_fences(&[ring.slots[ring.next].done], true, FENCE_TIMEOUT_NS) };
    }
}

/// SAFETY for every callback below: `handle` is the `Shared` `Gpu::open` put in the interface, alive until the core
/// has destroyed its context.
unsafe fn shared<'a>(handle: *mut c_void) -> &'a Shared {
    unsafe { &*handle.cast::<Shared>() }
}

unsafe extern "C" fn set_image(handle: *mut c_void, image: *const CoreImage, _semaphores: u32, _list: *const vk::Semaphore, _family: u32) {
    // No core Rewind runs passes semaphores: each submits its drawing to this same queue first.
    let handed = unsafe { image.as_ref() }.and_then(|i| {
        let range = &i.create_info.subresource_range;
        let format = pixel_format(i.create_info.format)?;
        Some(Handed { image: i.create_info.image, layout: i.layout, format, mip: range.base_mip_level, layer: range.base_array_layer })
    });
    unsafe { shared(handle) }.handed.set(handed);
}

unsafe extern "C" fn get_sync_index(handle: *mut c_void) -> u32 {
    unsafe { shared(handle) }.ring.borrow().next as u32
}

unsafe extern "C" fn get_sync_index_mask(_handle: *mut c_void) -> u32 {
    (1 << SLOTS) - 1
}

unsafe extern "C" fn wait_sync_index(handle: *mut c_void) {
    unsafe { shared(handle) }.wait_next();
}

unsafe extern "C" fn lock_queue(handle: *mut c_void) {
    unsafe { shared(handle) }.lock.lock();
}

unsafe extern "C" fn unlock_queue(handle: *mut c_void) {
    unsafe { shared(handle) }.lock.unlock();
}

/// Optional parts of the interface no core Rewind runs uses: each submits its own work.
unsafe extern "C" fn set_command_buffers(_handle: *mut c_void, _count: u32, _commands: *const vk::CommandBuffer) {}
unsafe extern "C" fn set_signal_semaphore(_handle: *mut c_void, _semaphore: vk::Semaphore) {}
