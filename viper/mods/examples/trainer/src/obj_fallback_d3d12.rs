//! Self-contained `.glb` / `.vrm` fallback renderer for FurrVI runtimes that do not expose
//! `viper_scene3d_register_glb` / `viper_scene3d_submit`.
//!
//! Uses ScriptHook VI's present callback (`shvi_api::present_register`, ABI 1.4) instead of
//! hooking `Present` / `ExecuteCommandLists` itself. SHVI owns the swap chain's presenting
//! queue on every runtime, and D3D12 only allows a command list that writes a swap-chain back
//! buffer to run on that queue (`DXGI_ERROR_ACCESS_DENIED` / `0x887A002B` otherwise), so this
//! module never creates, waits on or executes a queue: it only records into the open list SHVI
//! hands it (back buffer bound as RTV 0 in `RENDER_TARGET`).
//!
//! Each present when fallback instances are active:
//! 1. Snapshots the latest `(SceneCamera, Vec<Instance>)` submitted by the game tick thread.
//! 2. Software-rasterizes all visible `.glb` / `.vrm` meshes with Z-buffering and time-of-day
//!    Gouraud shading into a tightly cropped screen-space bounding box.
//! 3. Encodes pixels in the live backbuffer's exact `DXGI_FORMAT` into a persistently mapped
//!    `D3D12_HEAP_TYPE_UPLOAD` buffer (one ring slot per back-buffer index, which SHVI's
//!    per-buffer fence already retired) and copies opaque horizontal spans onto the
//!    backbuffer via `ID3D12GraphicsCommandList::CopyTextureRegion` (preserving the live
//!    GTA VI background).

use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, Ordering};

use viper::glb::GlbError;
use viper::scene3d::{Instance, SceneCamera, MAX_INSTANCES, MAX_SLOTS};

use super::obj_fallback_raster::RasterMesh;

// -------------------------------------------------------------------------------------------------
// D3D12 / DXGI ABI structs (Windows x64)
// -------------------------------------------------------------------------------------------------

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DxgiSampleDesc {
    pub count: u32,
    pub quality: u32,
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DxgiSwapChainDesc1 {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub stereo: i32,
    pub sample_desc: DxgiSampleDesc,
    pub buffer_usage: u32,
    pub buffer_count: u32,
    pub scaling: u32,
    pub swap_effect: u32,
    pub alpha_mode: u32,
    pub flags: u32,
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct D3D12CommandQueueDesc {
    pub type_: i32,
    pub priority: i32,
    pub flags: u32,
    pub node_mask: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct D3D12HeapProperties {
    pub type_: u32,
    pub cpu_page_property: u32,
    pub memory_pool_preference: u32,
    pub creation_node_mask: u32,
    pub visible_node_mask: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct D3D12ResourceDesc {
    pub dimension: u32,
    pub alignment: u64,
    pub width: u64,
    pub height: u32,
    pub depth_or_array_size: u16,
    pub mip_levels: u16,
    pub format: u32,
    pub sample_desc: DxgiSampleDesc,
    pub layout: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct D3D12ResourceTransitionBarrier {
    pub resource: *mut c_void,
    pub subresource: u32,
    pub state_before: u32,
    pub state_after: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct D3D12ResourceBarrier {
    pub type_: u32,
    pub flags: u32,
    pub transition: D3D12ResourceTransitionBarrier,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct D3D12SubresourceFootprint {
    pub format: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub row_pitch: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct D3D12PlacedSubresourceFootprint {
    pub offset: u64,
    pub footprint: D3D12SubresourceFootprint,
    pub _pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct D3D12TextureCopyLocationSubresource {
    pub resource: *mut c_void,
    pub type_: u32,
    pub _pad0: u32,
    pub subresource_index: u32,
    pub _union_pad: [u32; 7],
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct D3D12TextureCopyLocationFootprint {
    pub resource: *mut c_void,
    pub type_: u32,
    pub _pad0: u32,
    pub placed: D3D12PlacedSubresourceFootprint,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct D3D12Box {
    pub left: u32,
    pub top: u32,
    pub front: u32,
    pub right: u32,
    pub bottom: u32,
    pub back: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct D3D12Range {
    pub begin: usize,
    pub end: usize,
}

// -------------------------------------------------------------------------------------------------
// Shared cross-thread state (game tick thread -> DXGI Present thread)
// -------------------------------------------------------------------------------------------------

struct SyncCell<T>(UnsafeCell<T>);
unsafe impl<T> Sync for SyncCell<T> {}

struct SharedScene {
    meshes: Vec<Option<RasterMesh>>,
    camera: SceneCamera,
    instances: Vec<Instance>,
}

impl SharedScene {
    const fn new() -> Self {
        Self {
            meshes: Vec::new(),
            camera: SceneCamera {
                pos: [0.0; 3],
                fov_deg: 50.0,
                right: [1.0, 0.0, 0.0],
                time_hr: 12.0,
                forward: [0.0, 1.0, 0.0],
                fog_density: 0.0,
                up: [0.0, 0.0, 1.0],
                sun_elev: 0.0,
            },
            instances: Vec::new(),
        }
    }
}

static SCENE_LOCK: AtomicBool = AtomicBool::new(false);
static SCENE_DATA: SyncCell<SharedScene> = SyncCell(UnsafeCell::new(SharedScene::new()));
static HAS_FRAME: AtomicBool = AtomicBool::new(false);

#[inline]
fn try_lock(flag: &AtomicBool) -> bool {
    flag.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_ok()
}

#[inline]
fn spin_lock(flag: &AtomicBool) {
    while !try_lock(flag) {
        core::hint::spin_loop();
    }
}

#[inline]
fn unlock(flag: &AtomicBool) {
    flag.store(false, Ordering::Release);
}

/// Parses and stores a `.glb` / `.vrm` mesh in fallback slot `slot` (`0..MAX_SLOTS`).
/// Returns `(raster_verts, raster_tris, decoded_textures)` on success.
pub fn register_glb_bytes(slot: u32, bytes: &[u8]) -> Result<(usize, usize, usize), GlbError> {
    if slot >= MAX_SLOTS {
        return Err(GlbError::InvalidAccessor);
    }
    let mesh = RasterMesh::from_glb_bytes(bytes)?;
    let stats = (mesh.positions.len(), mesh.triangle_count(), mesh.textures.len());

    spin_lock(&SCENE_LOCK);
    unsafe {
        let s = &mut *SCENE_DATA.0.get();
        if s.meshes.len() < MAX_SLOTS as usize {
            s.meshes.resize(MAX_SLOTS as usize, None);
        }
        s.meshes[slot as usize] = Some(mesh);
    }
    unlock(&SCENE_LOCK);
    Ok(stats)
}

/// Publishes the current frame's camera and instances for the D3D12 `Present` hook to render.
pub fn submit(camera: &SceneCamera, instances: &[Instance]) {
    if instances.is_empty() {
        clear();
        return;
    }
    if !try_lock(&SCENE_LOCK) { return; }
    unsafe {
        let s = &mut *SCENE_DATA.0.get();
        s.camera = *camera;
        s.instances.clear();
        let n = instances.len().min(MAX_INSTANCES);
        s.instances.extend_from_slice(&instances[..n]);
    }
    HAS_FRAME.store(true, Ordering::Release);
    unlock(&SCENE_LOCK);
}

/// Clears the active fallback frame so `Present` performs zero rendering work.
pub fn clear() {
    HAS_FRAME.store(false, Ordering::Release);
    if try_lock(&SCENE_LOCK) {
        unsafe {
            let s = &mut *SCENE_DATA.0.get();
            s.instances.clear();
        }
        unlock(&SCENE_LOCK);
    }
}

/// Returns `true` if a mesh is currently registered in `slot`.
#[cfg(test)]
pub fn has_slot(slot: u32) -> bool {
    spin_lock(&SCENE_LOCK);
    let ok = unsafe {
        let s = &*SCENE_DATA.0.get();
        s.meshes.get(slot as usize).is_some_and(Option::is_some)
    };
    unlock(&SCENE_LOCK);
    ok
}

// -------------------------------------------------------------------------------------------------
// Windows x64 D3D12 Present / Present1 / ExecuteCommandLists COM vtable hook
// -------------------------------------------------------------------------------------------------

#[cfg(target_os = "windows")]
mod win_impl {
    use super::*;
    use alloc::format;
    use core::sync::atomic::AtomicUsize;
    use viper::__private::rt::win32;

    use super::super::obj_fallback_raster::{
        align_up, bytes_per_pixel, encode_row_into, extract_opaque_spans, Rasterizer,
        MAX_SPANS_PER_FRAME,
    };

    type Hwnd = *mut c_void;
    type Handle = *mut c_void;

    const PAGE_EXECUTE_READWRITE: u32 = 0x40;
    const D3D_FEATURE_LEVEL_11_0: u32 = 0xB000;
    const D3D12_COMMAND_LIST_TYPE_DIRECT: i32 = 0;
    const D3D12_HEAP_TYPE_UPLOAD: u32 = 2;
    const D3D12_RESOURCE_DIMENSION_BUFFER: u32 = 1;
    const D3D12_TEXTURE_LAYOUT_ROW_MAJOR: u32 = 1;
    const D3D12_RESOURCE_STATE_COMMON_PRESENT: u32 = 0;
    const D3D12_RESOURCE_STATE_COPY_DEST: u32 = 0x400;
    const D3D12_RESOURCE_STATE_GENERIC_READ: u32 = 0x0AC3;
    const D3D12_RESOURCE_BARRIER_TYPE_TRANSITION: u32 = 0;
    const D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES: u32 = 0xFFFF_FFFF;
    const D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX: u32 = 0;
    const D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT: u32 = 1;
    const DXGI_USAGE_RENDER_TARGET_OUTPUT: u32 = 1 << 5;
    const DXGI_SWAP_EFFECT_FLIP_DISCARD: u32 = 4;
    const DXGI_FORMAT_R8G8B8A8_UNORM: u32 = 28;
    const MAX_UPLOAD_BYTES: usize = 128 * 1024 * 1024;
    const MAX_CAPTURED_QUEUES: usize = 8;

    const IID_ID3D12_DEVICE: Guid = Guid {
        data1: 0x1898_19F1,
        data2: 0x1DB6,
        data3: 0x4B57,
        data4: [0xBE, 0x54, 0x18, 0x21, 0x33, 0x9B, 0x85, 0xF7],
    };
    const IID_ID3D12_COMMAND_QUEUE: Guid = Guid {
        data1: 0x0EC8_70A6,
        data2: 0x5D7E,
        data3: 0x4C22,
        data4: [0x8C, 0xFC, 0x5B, 0xAA, 0xE0, 0x76, 0x16, 0xED],
    };
    const IID_ID3D12_COMMAND_ALLOCATOR: Guid = Guid {
        data1: 0x6102_DEE4,
        data2: 0xAF59,
        data3: 0x4B09,
        data4: [0xB9, 0x99, 0xB4, 0x4D, 0x73, 0xF0, 0x9B, 0x24],
    };
    const IID_ID3D12_GRAPHICS_COMMAND_LIST: Guid = Guid {
        data1: 0x5B16_0D0F,
        data2: 0xAC1B,
        data3: 0x4185,
        data4: [0x8B, 0xA8, 0xB3, 0xAE, 0x42, 0xA5, 0xA4, 0x55],
    };
    const IID_ID3D12_FENCE: Guid = Guid {
        data1: 0x0A75_3DCF,
        data2: 0xC4D8,
        data3: 0x4B91,
        data4: [0xAD, 0xF6, 0xBE, 0x5A, 0x60, 0xD9, 0x5A, 0x76],
    };
    const IID_ID3D12_RESOURCE: Guid = Guid {
        data1: 0x6964_42BE,
        data2: 0xA72E,
        data3: 0x4059,
        data4: [0xBC, 0x79, 0x5B, 0x5C, 0x98, 0x04, 0x0F, 0xAD],
    };
    const IID_IDXGI_FACTORY2: Guid = Guid {
        data1: 0x50C8_3A1C,
        data2: 0xE072,
        data3: 0x4C48,
        data4: [0x87, 0xB0, 0x36, 0x30, 0xFA, 0x36, 0xA6, 0xD0],
    };
    const IID_IDXGI_SWAP_CHAIN3: Guid = Guid {
        data1: 0x94D9_9BDB,
        data2: 0xF1F8,
        data3: 0x4AB0,
        data4: [0xB2, 0x36, 0x7D, 0xA0, 0x17, 0x0E, 0xDA, 0xB1],
    };

    #[repr(C)]
    struct WndClassExW {
        cb_size: u32,
        style: u32,
        lpfn_wnd_proc: unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: *mut c_void,
        h_icon: *mut c_void,
        h_cursor: *mut c_void,
        hbr_background: *mut c_void,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
        h_icon_sm: *mut c_void,
    }

    type VirtualProtectFn = unsafe extern "system" fn(*mut c_void, usize, u32, *mut u32) -> i32;
    type LoadLibraryWFn = unsafe extern "system" fn(*const u16) -> *const u8;
    type GetModuleHandleWFn = unsafe extern "system" fn(*const u16) -> *mut c_void;
    type CreateEventWFn =
        unsafe extern "system" fn(*mut c_void, i32, i32, *const u16) -> Handle;
    type WaitForSingleObjectFn = unsafe extern "system" fn(Handle, u32) -> u32;
    type CloseHandleFn = unsafe extern "system" fn(Handle) -> i32;
    type GetCurrentThreadIdFn = unsafe extern "system" fn() -> u32;
    type RegisterClassExWFn = unsafe extern "system" fn(*const WndClassExW) -> u16;
    type UnregisterClassWFn = unsafe extern "system" fn(*const u16, *mut c_void) -> i32;
    type CreateWindowExWFn = unsafe extern "system" fn(
        u32,
        *const u16,
        *const u16,
        u32,
        i32,
        i32,
        i32,
        i32,
        Hwnd,
        *mut c_void,
        *mut c_void,
        *mut c_void,
    ) -> Hwnd;
    type DestroyWindowFn = unsafe extern "system" fn(Hwnd) -> i32;
    type DefWindowProcWFn = unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize;
    type D3D12CreateDeviceFn =
        unsafe extern "system" fn(*mut c_void, u32, *const Guid, *mut *mut c_void) -> i32;
    type CreateDxgiFactory1Fn = unsafe extern "system" fn(*const Guid, *mut *mut c_void) -> i32;
    type PresentFn = unsafe extern "system" fn(*mut c_void, u32, u32) -> i32;
    type Present1Fn =
        unsafe extern "system" fn(*mut c_void, u32, u32, *const c_void) -> i32;
    type ExecuteCommandListsFn =
        unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void);

    struct KernelFns {
        virtual_protect: VirtualProtectFn,
        load_library_w: LoadLibraryWFn,
        get_module_handle_w: GetModuleHandleWFn,
        create_event_w: CreateEventWFn,
        wait_for_single_object: WaitForSingleObjectFn,
        close_handle: CloseHandleFn,
    }

    fn to_wide_nul(s: &str) -> Vec<u16> {
        let mut w: Vec<u16> = s.encode_utf16().collect();
        w.push(0);
        w
    }

    unsafe fn resolve_kernel_sym(name: &str) -> Option<*const c_void> {
        win32::resolve_proc("kernel32.dll", name)
            .or_else(|| win32::resolve_proc("kernelbase.dll", name))
    }

    unsafe fn resolve_kernel() -> Option<KernelFns> {
        Some(KernelFns {
            virtual_protect: core::mem::transmute(resolve_kernel_sym("VirtualProtect")?),
            load_library_w: core::mem::transmute(resolve_kernel_sym("LoadLibraryW")?),
            get_module_handle_w: core::mem::transmute(resolve_kernel_sym("GetModuleHandleW")?),
            create_event_w: core::mem::transmute(resolve_kernel_sym("CreateEventW")?),
            wait_for_single_object: core::mem::transmute(resolve_kernel_sym(
                "WaitForSingleObject",
            )?),
            close_handle: core::mem::transmute(resolve_kernel_sym("CloseHandle")?),
        })
    }

    static GET_TID_FN: AtomicUsize = AtomicUsize::new(0);

    #[inline]
    unsafe fn current_thread_id() -> u32 {
        let mut p = GET_TID_FN.load(Ordering::Acquire);
        if p == 0 {
            if let Some(sym) = resolve_kernel_sym("GetCurrentThreadId") {
                p = sym as usize;
                GET_TID_FN.store(p, Ordering::Release);
            }
        }
        if p != 0 {
            let f: GetCurrentThreadIdFn = core::mem::transmute(p);
            f()
        } else {
            0
        }
    }

    // --- COM vtable helpers ---

    #[inline]
    unsafe fn vtable_fn(obj: *mut c_void, slot: usize) -> *const c_void {
        let vt = *(obj as *const *const *const c_void);
        *vt.add(slot)
    }

    #[inline]
    unsafe fn com_add_ref(obj: *mut c_void) -> u32 {
        if obj.is_null() {
            return 0;
        }
        let f: unsafe extern "system" fn(*mut c_void) -> u32 =
            core::mem::transmute(vtable_fn(obj, 1));
        f(obj)
    }

    #[inline]
    unsafe fn com_release(obj: *mut c_void) -> u32 {
        if obj.is_null() {
            return 0;
        }
        let f: unsafe extern "system" fn(*mut c_void) -> u32 =
            core::mem::transmute(vtable_fn(obj, 2));
        f(obj)
    }

    #[inline]
    unsafe fn com_qi(obj: *mut c_void, iid: &Guid) -> Option<*mut c_void> {
        if obj.is_null() {
            return None;
        }
        let f: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32 =
            core::mem::transmute(vtable_fn(obj, 0));
        let mut out: *mut c_void = core::ptr::null_mut();
        if f(obj, iid, &mut out) >= 0 && !out.is_null() {
            Some(out)
        } else {
            None
        }
    }

    unsafe fn get_device(obj: *mut c_void) -> Option<*mut c_void> {
        // IDXGIDeviceSubObject::GetDevice & ID3D12DeviceChild::GetDevice are both slot 7.
        let f: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32 =
            core::mem::transmute(vtable_fn(obj, 7));
        let mut out: *mut c_void = core::ptr::null_mut();
        if f(obj, &IID_ID3D12_DEVICE, &mut out) >= 0 && !out.is_null() {
            Some(out)
        } else {
            None
        }
    }

    unsafe fn swapchain_get_buffer(sc: *mut c_void, index: u32) -> Option<*mut c_void> {
        let f: unsafe extern "system" fn(*mut c_void, u32, *const Guid, *mut *mut c_void) -> i32 =
            core::mem::transmute(vtable_fn(sc, 9));
        let mut out: *mut c_void = core::ptr::null_mut();
        if f(sc, index, &IID_ID3D12_RESOURCE, &mut out) >= 0 && !out.is_null() {
            Some(out)
        } else {
            None
        }
    }

    unsafe fn swapchain3_current_backbuffer_index(sc: *mut c_void) -> u32 {
        if let Some(sc3) = com_qi(sc, &IID_IDXGI_SWAP_CHAIN3) {
            let f: unsafe extern "system" fn(*mut c_void) -> u32 =
                core::mem::transmute(vtable_fn(sc3, 36));
            let idx = f(sc3);
            com_release(sc3);
            idx
        } else {
            0
        }
    }

    unsafe fn queue_get_desc(queue: *mut c_void) -> D3D12CommandQueueDesc {
        let f: unsafe extern "system" fn(
            *mut c_void,
            *mut D3D12CommandQueueDesc,
        ) -> *mut D3D12CommandQueueDesc = core::mem::transmute(vtable_fn(queue, 18));
        let mut desc = D3D12CommandQueueDesc::default();
        let _ = f(queue, &mut desc);
        desc
    }

    unsafe fn queue_signal(queue: *mut c_void, fence: *mut c_void, value: u64) -> i32 {
        let f: unsafe extern "system" fn(*mut c_void, *mut c_void, u64) -> i32 =
            core::mem::transmute(vtable_fn(queue, 14));
        f(queue, fence, value)
    }

    unsafe fn queue_wait(queue: *mut c_void, fence: *mut c_void, value: u64) -> i32 {
        // ID3D12CommandQueue::Wait is vtable slot 15.
        let f: unsafe extern "system" fn(*mut c_void, *mut c_void, u64) -> i32 =
            core::mem::transmute(vtable_fn(queue, 15));
        f(queue, fence, value)
    }

    unsafe fn device_create_command_queue(dev: *mut c_void) -> Option<*mut c_void> {
        // ID3D12Device::CreateCommandQueue is vtable slot 8.
        let f: unsafe extern "system" fn(
            *mut c_void,
            *const D3D12CommandQueueDesc,
            *const Guid,
            *mut *mut c_void,
        ) -> i32 = core::mem::transmute(vtable_fn(dev, 8));
        let desc = D3D12CommandQueueDesc {
            type_: D3D12_COMMAND_LIST_TYPE_DIRECT,
            priority: 0,
            flags: 0,
            node_mask: 0,
        };
        let mut out: *mut c_void = core::ptr::null_mut();
        if f(dev, &desc, &IID_ID3D12_COMMAND_QUEUE, &mut out) >= 0 && !out.is_null() {
            Some(out)
        } else {
            None
        }
    }

    unsafe fn resource_get_desc(res: *mut c_void) -> D3D12ResourceDesc {
        let f: unsafe extern "system" fn(
            *mut c_void,
            *mut D3D12ResourceDesc,
        ) -> *mut D3D12ResourceDesc = core::mem::transmute(vtable_fn(res, 10));
        let mut desc = D3D12ResourceDesc::default();
        let _ = f(res, &mut desc);
        desc
    }

    unsafe fn resource_map(res: *mut c_void) -> Option<*mut u8> {
        let f: unsafe extern "system" fn(
            *mut c_void,
            u32,
            *const D3D12Range,
            *mut *mut c_void,
        ) -> i32 = core::mem::transmute(vtable_fn(res, 8));
        let read_none = D3D12Range { begin: 0, end: 0 };
        let mut ptr: *mut c_void = core::ptr::null_mut();
        if f(res, 0, &read_none, &mut ptr) >= 0 && !ptr.is_null() {
            Some(ptr as *mut u8)
        } else {
            None
        }
    }

    unsafe fn resource_unmap(res: *mut c_void) {
        let f: unsafe extern "system" fn(*mut c_void, u32, *const D3D12Range) =
            core::mem::transmute(vtable_fn(res, 9));
        f(res, 0, core::ptr::null());
    }

    unsafe fn device_create_command_allocator(dev: *mut c_void) -> Option<*mut c_void> {
        let f: unsafe extern "system" fn(*mut c_void, i32, *const Guid, *mut *mut c_void) -> i32 =
            core::mem::transmute(vtable_fn(dev, 9));
        let mut out: *mut c_void = core::ptr::null_mut();
        if f(
            dev,
            D3D12_COMMAND_LIST_TYPE_DIRECT,
            &IID_ID3D12_COMMAND_ALLOCATOR,
            &mut out,
        ) >= 0
            && !out.is_null()
        {
            Some(out)
        } else {
            None
        }
    }

    unsafe fn device_create_command_list(
        dev: *mut c_void,
        alloc: *mut c_void,
    ) -> Option<*mut c_void> {
        let f: unsafe extern "system" fn(
            *mut c_void,
            u32,
            i32,
            *mut c_void,
            *mut c_void,
            *const Guid,
            *mut *mut c_void,
        ) -> i32 = core::mem::transmute(vtable_fn(dev, 12));
        let mut out: *mut c_void = core::ptr::null_mut();
        if f(
            dev,
            0,
            D3D12_COMMAND_LIST_TYPE_DIRECT,
            alloc,
            core::ptr::null_mut(),
            &IID_ID3D12_GRAPHICS_COMMAND_LIST,
            &mut out,
        ) >= 0
            && !out.is_null()
        {
            Some(out)
        } else {
            None
        }
    }

    unsafe fn device_create_upload_buffer(dev: *mut c_void, byte_size: usize) -> Option<*mut c_void> {
        let f: unsafe extern "system" fn(
            *mut c_void,
            *const D3D12HeapProperties,
            u32,
            *const D3D12ResourceDesc,
            u32,
            *const c_void,
            *const Guid,
            *mut *mut c_void,
        ) -> i32 = core::mem::transmute(vtable_fn(dev, 27));
        let heap = D3D12HeapProperties {
            type_: D3D12_HEAP_TYPE_UPLOAD,
            cpu_page_property: 0,
            memory_pool_preference: 0,
            creation_node_mask: 1,
            visible_node_mask: 1,
        };
        let desc = D3D12ResourceDesc {
            dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            alignment: 0,
            width: byte_size as u64,
            height: 1,
            depth_or_array_size: 1,
            mip_levels: 1,
            format: 0,
            sample_desc: DxgiSampleDesc {
                count: 1,
                quality: 0,
            },
            layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            flags: 0,
        };
        let mut out: *mut c_void = core::ptr::null_mut();
        if f(
            dev,
            &heap,
            0,
            &desc,
            D3D12_RESOURCE_STATE_GENERIC_READ,
            core::ptr::null(),
            &IID_ID3D12_RESOURCE,
            &mut out,
        ) >= 0
            && !out.is_null()
        {
            Some(out)
        } else {
            None
        }
    }

    unsafe fn device_create_fence(dev: *mut c_void) -> Option<*mut c_void> {
        let f: unsafe extern "system" fn(
            *mut c_void,
            u64,
            i32,
            *const Guid,
            *mut *mut c_void,
        ) -> i32 = core::mem::transmute(vtable_fn(dev, 36));
        let mut out: *mut c_void = core::ptr::null_mut();
        if f(dev, 0, 0, &IID_ID3D12_FENCE, &mut out) >= 0 && !out.is_null() {
            Some(out)
        } else {
            None
        }
    }

    unsafe fn cmd_alloc_reset(alloc: *mut c_void) -> i32 {
        let f: unsafe extern "system" fn(*mut c_void) -> i32 =
            core::mem::transmute(vtable_fn(alloc, 8));
        f(alloc)
    }

    unsafe fn cmd_list_close(list: *mut c_void) -> i32 {
        let f: unsafe extern "system" fn(*mut c_void) -> i32 =
            core::mem::transmute(vtable_fn(list, 9));
        f(list)
    }

    unsafe fn cmd_list_reset(list: *mut c_void, alloc: *mut c_void) -> i32 {
        let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> i32 =
            core::mem::transmute(vtable_fn(list, 10));
        f(list, alloc, core::ptr::null_mut())
    }

    unsafe fn cmd_list_copy_texture_region(
        list: *mut c_void,
        dst: &D3D12TextureCopyLocationSubresource,
        dst_x: u32,
        dst_y: u32,
        src: &D3D12TextureCopyLocationFootprint,
        src_box: &D3D12Box,
    ) {
        let f: unsafe extern "system" fn(
            *mut c_void,
            *const D3D12TextureCopyLocationSubresource,
            u32,
            u32,
            u32,
            *const D3D12TextureCopyLocationFootprint,
            *const D3D12Box,
        ) = core::mem::transmute(vtable_fn(list, 16));
        f(list, dst, dst_x, dst_y, 0, src, src_box);
    }

    unsafe fn cmd_list_resource_barriers(list: *mut c_void, barriers: &[D3D12ResourceBarrier]) {
        let f: unsafe extern "system" fn(*mut c_void, u32, *const D3D12ResourceBarrier) =
            core::mem::transmute(vtable_fn(list, 26));
        f(list, barriers.len() as u32, barriers.as_ptr());
    }

    unsafe fn fence_completed_value(fence: *mut c_void) -> u64 {
        let f: unsafe extern "system" fn(*mut c_void) -> u64 =
            core::mem::transmute(vtable_fn(fence, 8));
        f(fence)
    }

    unsafe fn fence_set_event(fence: *mut c_void, value: u64, event: Handle) -> i32 {
        let f: unsafe extern "system" fn(*mut c_void, u64, Handle) -> i32 =
            core::mem::transmute(vtable_fn(fence, 9));
        f(fence, value, event)
    }

    unsafe fn patch_vtable_slot(slot: *mut usize, new_fn: usize) -> Option<usize> {
        let k = resolve_kernel()?;
        let mut old_prot: u32 = 0;
        if (k.virtual_protect)(
            slot as *mut c_void,
            core::mem::size_of::<usize>(),
            PAGE_EXECUTE_READWRITE,
            &mut old_prot,
        ) == 0
        {
            return None;
        }
        let prev = core::ptr::read_volatile(slot);
        core::ptr::write_volatile(slot, new_fn);
        let mut dummy: u32 = 0;
        let _ = (k.virtual_protect)(
            slot as *mut c_void,
            core::mem::size_of::<usize>(),
            old_prot,
            &mut dummy,
        );
        Some(prev)
    }

    // --- SHVI present-callback backend -------------------------------------------------------
    //
    // D3D12 only allows a command list that references a swap-chain back buffer to run on that
    // swap chain's own queue (anything else ends in DXGI_ERROR_ACCESS_DENIED / 0x887A002B device
    // removal). ScriptHook VI's overlay already attaches to the right queue (creation hook /
    // host present) on every FurrVI runtime, so instead of hooking Present/ExecuteCommandLists
    // and submitting on a queue of our own, we register a `present_register` callback and only
    // *record* into the open command list SHVI hands us (back buffer bound in RENDER_TARGET).
    // SHVI waits on its per-buffer fence before reusing a back-buffer index, so a ring of upload
    // buffers indexed by `back_buffer_index` is never rewritten while the GPU still reads it.

    static HOOKS_INSTALLED: AtomicBool = AtomicBool::new(false);
    static ACTIVE: AtomicBool = AtomicBool::new(false);
    static PIPE_LOCK: AtomicBool = AtomicBool::new(false);
    static UNREGISTER_FN: AtomicUsize = AtomicUsize::new(0);
    static LOGGED_FIRST_PRESENT: AtomicBool = AtomicBool::new(false);
    static LOGGED_BAD_FMT: AtomicBool = AtomicBool::new(false);
    static LOGGED_ENSURE_FAIL: AtomicBool = AtomicBool::new(false);
    static LOGGED_FIRST_DRAW: AtomicBool = AtomicBool::new(false);
    static DEVICE_FAULTED: AtomicBool = AtomicBool::new(false);

    const RING: usize = 8;
    const PTR: usize = core::mem::size_of::<usize>();
    /// `shvi_api` layout: 8-byte header, then 16 function pointers precede `present_register`.
    const SHVI_API_PRESENT_REGISTER_OFFSET: usize = 8 + 16 * PTR;
    const SHVI_API_PRESENT_UNREGISTER_OFFSET: usize = SHVI_API_PRESENT_REGISTER_OFFSET + PTR;
    const SHVI_API_MIN_SIZE: usize = SHVI_API_PRESENT_UNREGISTER_OFFSET + PTR;
    const D3D12_RESOURCE_STATE_RENDER_TARGET: u32 = 0x4;

    /// `shvi_present_info` (ABI 1.4).
    #[repr(C)]
    struct ShviPresentInfo {
        struct_size: u32,
        width: u32,
        height: u32,
        format: u32,
        swap_chain: *mut c_void,
        device: *mut c_void,
        queue: *mut c_void,
        command_list: *mut c_void,
        back_buffer_index: u32,
    }

    // The C ABI layouts these raw calls depend on; a field change must fail the build, not the game.
    const _: () = {
        assert!(core::mem::size_of::<ShviPresentInfo>() == 16 + 4 * PTR + 8);
        assert!(core::mem::size_of::<D3D12TextureCopyLocationSubresource>() == 48);
        assert!(core::mem::size_of::<D3D12TextureCopyLocationFootprint>() == 48);
        assert!(core::mem::size_of::<D3D12ResourceBarrier>() == 32);
    };

    unsafe fn device_get_removed_reason(dev: *mut c_void) -> i32 {
        // ID3D12Device::GetDeviceRemovedReason is vtable slot 37.
        let f: unsafe extern "system" fn(*mut c_void) -> i32 =
            core::mem::transmute(vtable_fn(dev, 37));
        f(dev)
    }

    #[derive(Clone, Copy)]
    struct UploadSlot {
        buf: *mut c_void,
        ptr: *mut u8,
        size: usize,
    }

    impl UploadSlot {
        const EMPTY: Self = Self {
            buf: core::ptr::null_mut(),
            ptr: core::ptr::null_mut(),
            size: 0,
        };
    }

    struct GpuPipeline {
        device: *mut c_void,
        slots: [UploadSlot; RING],
        rasterizer: Rasterizer,
        spans: Vec<(u32, u32, u32)>,
        frame_instances: Vec<Instance>,
    }

    impl GpuPipeline {
        const fn new() -> Self {
            Self {
                device: core::ptr::null_mut(),
                slots: [UploadSlot::EMPTY; RING],
                rasterizer: Rasterizer::new(),
                spans: Vec::new(),
                frame_instances: Vec::new(),
            }
        }

        unsafe fn release_slot(&mut self, i: usize) {
            let s = self.slots[i];
            if !s.buf.is_null() {
                if !s.ptr.is_null() {
                    resource_unmap(s.buf);
                }
                com_release(s.buf);
            }
            self.slots[i] = UploadSlot::EMPTY;
        }

        unsafe fn bind_device(&mut self, dev: *mut c_void) {
            if self.device == dev {
                return;
            }
            for i in 0..RING {
                self.release_slot(i);
            }
            if !self.device.is_null() {
                com_release(self.device);
            }
            com_add_ref(dev);
            self.device = dev;
        }

        /// The ring slot for back-buffer index `i`, grown to `needed` bytes. SHVI already waited
        /// for this index's previous frame, so replacing the buffer here is safe.
        unsafe fn ensure_slot(&mut self, i: usize, needed: usize) -> Option<UploadSlot> {
            if needed == 0 || needed > MAX_UPLOAD_BYTES {
                return None;
            }
            let cur = self.slots[i];
            if cur.size >= needed && !cur.ptr.is_null() {
                return Some(cur);
            }
            self.release_slot(i);
            let cap = ((needed + 65535) & !65535).min(MAX_UPLOAD_BYTES);
            let buf = device_create_upload_buffer(self.device, cap)?;
            let Some(ptr) = resource_map(buf) else {
                com_release(buf);
                return None;
            };
            self.slots[i] = UploadSlot { buf, ptr, size: cap };
            Some(self.slots[i])
        }
    }

    static PIPELINE: SyncCell<GpuPipeline> = SyncCell(UnsafeCell::new(GpuPipeline::new()));

    unsafe extern "C" fn present_cb(info: *const ShviPresentInfo, _user: *mut c_void) {
        if info.is_null()
            || !ACTIVE.load(Ordering::Acquire)
            || !HAS_FRAME.load(Ordering::Acquire)
            || DEVICE_FAULTED.load(Ordering::Acquire)
        {
            return;
        }
        if !try_lock(&PIPE_LOCK) {
            return;
        }
        record_overlay(&*info);
        unlock(&PIPE_LOCK);
    }

    unsafe fn record_overlay(info: &ShviPresentInfo) {
        // The struct is append-only across SHVI minors: never read fields an older host didn't send.
        if (info.struct_size as usize) < core::mem::size_of::<ShviPresentInfo>() {
            return;
        }
        let idx = info.back_buffer_index as usize;
        let list = info.command_list;
        let dev = info.device;
        let sc = info.swap_chain;
        if idx >= RING || list.is_null() || dev.is_null() || sc.is_null() {
            return;
        }
        if !LOGGED_FIRST_PRESENT.swap(true, Ordering::AcqRel) {
            viper::log!(
                "objects[d3d12-fallback]: SHVI present callback active (sc=0x{:x}, q=0x{:x}, {}x{} fmt={})",
                sc as usize,
                info.queue as usize,
                info.width,
                info.height,
                info.format
            );
        }
        let format = info.format;
        let Some(bpp) = bytes_per_pixel(format) else {
            if !LOGGED_BAD_FMT.swap(true, Ordering::AcqRel) {
                viper::log!("objects[d3d12-fallback]: unsupported swapchain DXGI_FORMAT={}", format);
            }
            return;
        };
        if device_get_removed_reason(dev) < 0 {
            if !DEVICE_FAULTED.swap(true, Ordering::AcqRel) {
                viper::log!("objects[d3d12-fallback]: device already removed; overlay off");
            }
            return;
        }
        let screen_w = info.width;
        let screen_h = info.height;
        if screen_w == 0 || screen_h == 0 {
            return;
        }

        let pipe = &mut *PIPELINE.0.get();
        pipe.bind_device(dev);

        let region = if try_lock(&SCENE_LOCK) {
            let s = &*SCENE_DATA.0.get();
            pipe.frame_instances.clear();
            pipe.frame_instances.extend_from_slice(&s.instances);
            let cam = s.camera;
            let reg = pipe.rasterizer.render_scene(
                &s.meshes,
                &cam,
                &pipe.frame_instances,
                screen_w,
                screen_h,
            );
            unlock(&SCENE_LOCK);
            reg
        } else {
            None
        };
        let Some(region) = region else {
            return;
        };

        let row_pitch = align_up(region.width * bpp, 256);
        let upload_bytes = (row_pitch as usize) * (region.height as usize);
        let Some(slot) = pipe.ensure_slot(idx, upload_bytes) else {
            if !LOGGED_ENSURE_FAIL.swap(true, Ordering::AcqRel) {
                viper::log!("objects[d3d12-fallback]: upload buffer ({} bytes) unavailable", upload_bytes);
            }
            return;
        };

        pipe.spans.clear();
        let rw = region.width as usize;
        for ry in 0..region.height {
            let src_start = (ry as usize) * rw;
            let depth_row = &pipe.rasterizer.depth[src_start..src_start + rw];
            let before = pipe.spans.len();
            extract_opaque_spans(depth_row, ry, MAX_SPANS_PER_FRAME, &mut pipe.spans);
            if pipe.spans.len() > before {
                let dst_row = core::slice::from_raw_parts_mut(
                    slot.ptr.add((ry as usize) * (row_pitch as usize)),
                    row_pitch as usize,
                );
                let _ = encode_row_into(
                    dst_row,
                    &pipe.rasterizer.pixels[src_start..src_start + rw],
                    format,
                );
            }
        }
        if pipe.spans.is_empty() {
            return;
        }

        let Some(backbuffer) = swapchain_get_buffer(sc, info.back_buffer_index) else {
            return;
        };

        let to_copy = [D3D12ResourceBarrier {
            type_: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            flags: 0,
            transition: D3D12ResourceTransitionBarrier {
                resource: backbuffer,
                subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                state_before: D3D12_RESOURCE_STATE_RENDER_TARGET,
                state_after: D3D12_RESOURCE_STATE_COPY_DEST,
            },
        }];
        cmd_list_resource_barriers(list, &to_copy);

        let dst_loc = D3D12TextureCopyLocationSubresource {
            resource: backbuffer,
            type_: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            _pad0: 0,
            subresource_index: 0,
            _union_pad: [0; 7],
        };
        let src_loc = D3D12TextureCopyLocationFootprint {
            resource: slot.buf,
            type_: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            _pad0: 0,
            placed: D3D12PlacedSubresourceFootprint {
                offset: 0,
                footprint: D3D12SubresourceFootprint {
                    format,
                    width: region.width,
                    height: region.height,
                    depth: 1,
                    row_pitch,
                },
                _pad: 0,
            },
        };
        for &(ry, x0, x1) in &pipe.spans {
            if ry >= region.height || region.y.saturating_add(ry) >= screen_h {
                continue;
            }
            let max_x = region.width.min(screen_w.saturating_sub(region.x));
            let cx1 = x1.min(max_x);
            if x0 >= cx1 {
                continue;
            }
            let src_box = D3D12Box {
                left: x0,
                top: ry,
                front: 0,
                right: cx1,
                bottom: ry + 1,
                back: 1,
            };
            cmd_list_copy_texture_region(list, &dst_loc, region.x + x0, region.y + ry, &src_loc, &src_box);
        }

        let to_rt = [D3D12ResourceBarrier {
            type_: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            flags: 0,
            transition: D3D12ResourceTransitionBarrier {
                resource: backbuffer,
                subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                state_before: D3D12_RESOURCE_STATE_COPY_DEST,
                state_after: D3D12_RESOURCE_STATE_RENDER_TARGET,
            },
        }];
        cmd_list_resource_barriers(list, &to_rt);
        com_release(backbuffer);

        if !LOGGED_FIRST_DRAW.swap(true, Ordering::AcqRel) {
            viper::log!(
                "objects[d3d12-fallback]: first 3D frame recorded ({}x{} fmt={} bbox={}x{} spans={})",
                screen_w,
                screen_h,
                format,
                region.width,
                region.height,
                pipe.spans.len()
            );
        }
    }

    pub fn install_hooks() -> Result<(), String> {
        if HOOKS_INSTALLED.load(Ordering::Acquire) {
            ACTIVE.store(true, Ordering::Release);
            return Ok(());
        }
        unsafe {
            let base = win32::find_module("shvi_core.dll")
                .ok_or_else(|| String::from("shvi_core_not_loaded"))?;
            let get_api: unsafe extern "C" fn(u32) -> *const u8 = core::mem::transmute(
                win32::find_export(base, "shvi_get_api")
                    .ok_or_else(|| String::from("no_shvi_get_api"))?,
            );
            let api = get_api(1);
            if api.is_null() {
                return Err(String::from("shvi_api_null"));
            }
            let size = *(api as *const u32) as usize;
            if size < SHVI_API_MIN_SIZE {
                return Err(format!("shvi_api_too_old(size={})", size));
            }
            let reg = *(api.add(SHVI_API_PRESENT_REGISTER_OFFSET) as *const usize);
            let unreg = *(api.add(SHVI_API_PRESENT_UNREGISTER_OFFSET) as *const usize);
            if reg == 0 || unreg == 0 {
                return Err(String::from("shvi_present_register_missing"));
            }
            let reg: unsafe extern "C" fn(
                unsafe extern "C" fn(*const ShviPresentInfo, *mut c_void),
                *mut c_void,
            ) -> i32 = core::mem::transmute(reg);
            let rc = reg(present_cb, core::ptr::null_mut());
            if rc != 0 {
                return Err(format!("shvi_present_register_rc={}", rc));
            }
            UNREGISTER_FN.store(unreg, Ordering::Release);
            HOOKS_INSTALLED.store(true, Ordering::Release);
            ACTIVE.store(true, Ordering::Release);
            viper::log!("objects[d3d12-fallback]: registered SHVI present callback (records on the swap chain's own queue)");
            Ok(())
        }
    }

    #[allow(dead_code)]
    pub fn uninstall() {
        ACTIVE.store(false, Ordering::Release);
        clear();
        if !HOOKS_INSTALLED.swap(false, Ordering::AcqRel) {
            return;
        }
        unsafe {
            let unreg = UNREGISTER_FN.swap(0, Ordering::AcqRel);
            if unreg != 0 {
                let f: unsafe extern "C" fn(
                    unsafe extern "C" fn(*const ShviPresentInfo, *mut c_void),
                    *mut c_void,
                ) -> i32 = core::mem::transmute(unreg);
                let _ = f(present_cb, core::ptr::null_mut());
            }
        }
        // Upload buffers are intentionally left to the process: the GPU may still read the last
        // recorded frame and D3D12 does not defer resource destruction.
        spin_lock(&SCENE_LOCK);
        unsafe {
            let s = &mut *SCENE_DATA.0.get();
            s.instances.clear();
            s.meshes.clear();
        }
        unlock(&SCENE_LOCK);
        LOGGED_FIRST_PRESENT.store(false, Ordering::Release);
        LOGGED_FIRST_DRAW.store(false, Ordering::Release);
        DEVICE_FAULTED.store(false, Ordering::Release);
    }

    #[allow(dead_code)]
    pub fn is_installed() -> bool {
        HOOKS_INSTALLED.load(Ordering::Acquire)
    }
}

#[cfg(not(target_os = "windows"))]
mod win_impl {
    use super::*;
    static INSTALLED: AtomicBool = AtomicBool::new(false);

    pub fn install_hooks() -> Result<(), String> {
        INSTALLED.store(true, Ordering::Release);
        Ok(())
    }

    #[allow(dead_code)]
    pub fn uninstall() {
        INSTALLED.store(false, Ordering::Release);
        clear();
        spin_lock(&SCENE_LOCK);
        unsafe {
            let s = &mut *SCENE_DATA.0.get();
            s.instances.clear();
            s.meshes.clear();
        }
        unlock(&SCENE_LOCK);
    }

    pub fn is_installed() -> bool {
        INSTALLED.load(Ordering::Acquire)
    }
}

#[allow(unused_imports)]
pub use win_impl::{install_hooks, is_installed, uninstall};
