//! VMEM: one CDRAM block, mapped for the GPU, carved up by a first-fit allocator.
//!
//! CDRAM is the Vita's 128 MiB of video memory (about 112 MiB of it for applications). Display
//! buffers, the depth buffer, ring buffers, shader code, textures and vertex data all live here.
//! The heap reports its use and peak so every build summary can say how close it is to the budget.

use crate::free_list::FreeList;
use crate::{GxmError, check};
use std::ffi::c_void;
use vitasdk_sys::*;

/// CDRAM blocks are sized in 256 KiB steps.
const CDRAM_GRANULE: u32 = 256 * 1024;

/// One allocation in the heap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuAlloc {
    pub(crate) offset: u32,
    pub(crate) size: u32,
    pub(crate) ptr: *mut u8,
}

// SAFETY: the pointer is into a process-wide mapped block; the allocation itself is a plain range.
unsafe impl Send for GpuAlloc {}

impl GpuAlloc {
    pub fn ptr(&self) -> *mut u8 {
        self.ptr
    }
    pub fn size(&self) -> u32 {
        self.size
    }
    /// The part of this allocation from `bytes` on, to draw from an offset into a stream.
    /// A view: never free it (free the allocation it came from).
    pub fn offset_by(&self, bytes: u32) -> GpuAlloc {
        assert!(bytes <= self.size, "offset past the allocation");
        GpuAlloc {
            offset: self.offset + bytes,
            size: self.size - bytes,
            // SAFETY: `bytes` is within the allocation (checked above).
            ptr: unsafe { self.ptr.add(bytes as usize) },
        }
    }
    /// The allocation as bytes the CPU can write (CDRAM is uncached and write-combined: write
    /// it sequentially, never read it back).
    ///
    /// # Safety
    /// The GPU must not be reading this range while it is written.
    pub unsafe fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: the range lies inside the mapped heap block (see `VramHeap::alloc`).
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.size as usize) }
    }
}

/// The VMEM heap.
pub struct VramHeap {
    uid: SceUID,
    base: *mut u8,
    list: FreeList,
}

impl VramHeap {
    /// Allocates and maps `size` bytes of CDRAM (rounded up to 256 KiB).
    pub fn new(size: u32) -> Result<Self, GxmError> {
        let size = size.div_ceil(CDRAM_GRANULE) * CDRAM_GRANULE;
        // SAFETY: allocates a new block owned by this heap; the name is a C string.
        let uid = check("sceKernelAllocMemBlock(CDRAM)", unsafe {
            sceKernelAllocMemBlock(
                c"horizon_vram".as_ptr(),
                SCE_KERNEL_MEMBLOCK_TYPE_USER_CDRAM_RW,
                size,
                std::ptr::null_mut(),
            )
        })?;
        let mut base: *mut c_void = std::ptr::null_mut();
        // SAFETY: `uid` is the block just allocated.
        check("sceKernelGetMemBlockBase", unsafe {
            sceKernelGetMemBlockBase(uid, &mut base)
        })?;
        // SAFETY: maps the whole block for GPU reads and writes; it stays mapped for the heap's life.
        check("sceGxmMapMemory", unsafe {
            sceGxmMapMemory(base, size, SCE_GXM_MEMORY_ATTRIB_RW)
        })?;
        Ok(Self {
            uid,
            base: base.cast(),
            list: FreeList::new(size),
        })
    }

    pub fn alloc(&mut self, size: u32, align: u32) -> Result<GpuAlloc, GxmError> {
        match self.list.alloc(size, align.max(1).next_power_of_two()) {
            // SAFETY: `offset + size` is within the block (the free list never exceeds it).
            Some((offset, size)) => Ok(GpuAlloc {
                offset,
                size,
                ptr: unsafe { self.base.add(offset as usize) },
            }),
            None => Err(GxmError::OutOfVram {
                wanted: size,
                free: self.list.largest_free(),
            }),
        }
    }

    /// Returns an allocation. The caller makes sure the GPU is done with it (see `Gpu::retire`).
    pub fn free(&mut self, alloc: GpuAlloc) {
        self.list.free(alloc.offset, alloc.size);
    }

    pub fn size(&self) -> u32 {
        self.list.size()
    }
    pub fn used(&self) -> u32 {
        self.list.used()
    }
    pub fn peak(&self) -> u32 {
        self.list.peak()
    }
}

impl Drop for VramHeap {
    fn drop(&mut self) {
        // SAFETY: the block was mapped and allocated in `new`; the GPU has finished (Gpu drops it last).
        unsafe {
            sceGxmUnmapMemory(self.base.cast());
            sceKernelFreeMemBlock(self.uid);
        }
    }
}

/// Memory rewritten every frame (streamed vertices): one region per frame slot. Writing always
/// goes to the region of the frame being built, which no frame in flight reads (see
/// `Gpu::frame_slot`), so the write needs no wait and no `unsafe` at the caller.
pub struct FrameStream {
    regions: Vec<GpuAlloc>,
}

impl FrameStream {
    pub fn new(gpu: &mut crate::Gpu, bytes_per_slot: u32) -> Result<Self, GxmError> {
        let regions = (0..crate::gpu::DISPLAY_BUFFERS)
            .map(|_| gpu.vram().alloc(bytes_per_slot, 16))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { regions })
    }

    /// The most elements of `T` one frame's region holds.
    pub fn capacity<T>(&self) -> usize {
        self.regions[0].size as usize / size_of::<T>()
    }

    /// Copies as much of `data` as fits into this frame's region; returns the region and how
    /// many elements were written.
    pub fn write<T: Copy>(&self, gpu: &crate::Gpu, data: &[T]) -> (GpuAlloc, usize) {
        let region = self.regions[gpu.frame_slot()];
        let count = data.len().min(self.capacity::<T>());
        // SAFETY: the region belongs to the frame being built and holds `count` elements.
        unsafe {
            std::ptr::copy_nonoverlapping(
                data.as_ptr().cast::<u8>(),
                region.ptr,
                count * size_of::<T>(),
            );
        }
        (region, count)
    }
}
